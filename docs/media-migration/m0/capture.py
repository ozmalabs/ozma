#!/usr/bin/env python3
"""Capture deterministic M0 media fixtures from the in-tree Python controller.

Run from the repository root:
  python3 docs/media-migration/m0/capture.py
  python3 docs/media-migration/m0/capture.py --check

Only synthetic identities and in-memory/fake providers are used. A fresh JWT
key is generated for each run and neither the key nor tokens are serialized.
The catalog API is the real FastAPI route and MediaIndex; decision, failure,
recovery and receiver cases invoke the real Python domain methods with fake
provider/receiver seams. No provider mutation or playback is sent.
"""
from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import uuid
from datetime import datetime, timedelta, timezone
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
CONTROLLER = REPO / "controller"
OUT = HERE / "fixtures"
sys.dont_write_bytecode = True
ISOLATED_ENV_PREFIXES = (
    "OZMA_MEDIA_", "OZMA_JELLYFIN_", "OZMA_KODI_", "OZMA_SEERR_", "OZMA_RADARR_",
)


def _compact(value):
    return json.loads(json.dumps(value, sort_keys=True, ensure_ascii=False))


def _scrub(value):
    """Mask generated wall-clock observations while retaining their field type."""
    if isinstance(value, str):
        value = re.sub(r"(?i)(api_key=)[^&\s]+", r"\1<ticket>", value)
        value = re.sub(
            r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}",
            "<opaque-id>", value,
        )
        return re.sub(r"(?<![0-9a-fA-F])[0-9a-fA-F]{32}(?![0-9a-fA-F])", "<opaque-id>", value)
    if isinstance(value, dict):
        return {
            key: (
                "<timestamp>" if key in {"observed_at", "updated_at", "created_at", "reviewed_at", "expires_at"} and isinstance(item, str) and "T" in item
                else "<path-digest>" if key == "destination_path_sha256"
                else "<opaque-id>" if key == "entry_id" and isinstance(item, str)
                else "<opaque-id>" if key in {"job_id", "idempotency_key", "session_id"} and isinstance(item, str)
                else _scrub(item)
            )
            for key, item in value.items()
        }
    if isinstance(value, list):
        return [_scrub(item) for item in value]
    return value


def _capture_json_key_order(cases: list[dict]) -> None:
    """Retain sanitized route JSON text with source key order and integer values."""
    for case in cases:
        response = case.get("response")
        if not isinstance(response, dict) or "json" not in response:
            continue
        response["json_text_key_order"] = json.dumps(
            response["json"], ensure_ascii=False, separators=(",", ":"),
            sort_keys=False,
        )


def _credential_context_vectors(catalog_doc: dict) -> list[dict]:
    """Map sanitized direct-stream behavior into the proposed ABI 1.6 context."""
    source_order = (
        ("query", "api_key"),
        ("header", "x-emby-token"),
        ("header", "authorization"),
    )
    wanted = (
        "compat.direct-stream-invalid-ticket-header-fallback",
        "compat.authorization.direct-stream-invalid-ticket-header-fallback",
        "compat.emby.direct-stream-invalid-ticket-header-fallback",
        "compat.emby.authorization.direct-stream-invalid-ticket-header-fallback",
        "compat.direct-stream-invalid-ticket-denied",
        "compat.authorization.direct-stream-invalid-ticket-denied",
        "compat.emby.direct-stream-invalid-ticket-denied",
        "compat.emby.authorization.direct-stream-invalid-ticket-denied",
        "compat.direct-stream-valid-ticket-priority",
        "compat.emby.direct-stream-valid-ticket-priority",
        "compat.direct-stream-header-source-order",
        "compat.emby.direct-stream-header-source-order",
    )
    expected_status = {
        case_id: 206 if "header-fallback" in case_id or "valid-ticket-priority" in case_id else 401
        for case_id in wanted
    }
    cases = {case["id"]: case for case in catalog_doc["cases"]}
    missing = [case_id for case_id in wanted if case_id not in cases]
    if missing:
        raise RuntimeError("direct-stream credential source cases missing: " + ", ".join(missing))

    vectors = []
    for case_id in wanted:
        case = cases[case_id]
        if case["response"]["status"] != expected_status[case_id]:
            raise RuntimeError(
                f"direct-stream credential outcome changed for {case_id}: "
                f"expected {expected_status[case_id]}, got {case['response']['status']}"
            )
        request = case["request"]
        headers = request.get("headers") or {}
        query = request.get("query") or {}
        normalized_headers = {name.lower(): value for name, value in headers.items()}
        present = []
        forwarded_headers = dict(headers)
        forwarded_query = dict(query)
        for location, name in source_order:
            if location == "query":
                if name not in query:
                    continue
                value = query[name]
                del forwarded_query[name]
            else:
                if name not in normalized_headers:
                    continue
                value = normalized_headers[name]
                original_name = next(key for key in headers if key.lower() == name)
                del forwarded_headers[original_name]
            present.append({
                "kind": "jellyfin_stream",
                "in": location,
                "name": name,
                "value": value,
            })
        vectors.append({
            "id": case_id,
            "source_case": case_id,
            "alias": "emby" if case_id.startswith("compat.emby.") else "canonical",
            "ordered_context_credentials": present,
            "expected_forwarded_request": {
                "headers": forwarded_headers,
                "query": forwarded_query,
            },
            "expected_log_behavior": "credential-values-omitted",
            "expected_status": case["response"]["status"],
            "expected_legacy_decision": request.get("expected"),
            "requirement": (
                "Preserve every present declared credential source in route order; "
                "strip each source from the forwarded request and never log its value. "
                "The stream handler validates api_key as a scoped ticket first, then "
                "uses the first-present MediaBrowser header according to legacy order."
            ),
        })
    return vectors


def capture_catalog() -> dict:
    from fastapi.testclient import TestClient

    sys.path[:0] = [str(REPO), str(CONTROLLER)]
    from api import build_app
    from auth import AuthConfig, create_jwt
    from delivery_offers import (
        DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness,
    )
    from jellyfin_compat import (
        JellyfinCompatibilityRuntime, PlaybackSessionLimitError,
        PlaybackTicketLimitError,
        build_router as build_jellyfin_compat_router,
    )
    from jellyfin_auth import jellyfin_authorization_header
    from media_acquisition import AcquisitionRecord, AcquisitionState
    from media_router import MediaItem, MediaRouter, MediaRouterConfig, MediaRouterError
    from media_index import MediaIndex, ProviderMediaItem
    from routing.formats import AudioFormat, MediaPresentationFormat, VideoFormat
    import routing.probe
    from scenarios import ScenarioManager
    from state import AppState
    from stream import StreamManager
    from transport import IdentityKeyPair
    from users import UserManager
    from controller.voice_seerr import Seerr
    original_seerr_find = Seerr.find
    original_media_env = {
        key: value for key, value in os.environ.items()
        if key.startswith(ISOLATED_ENV_PREFIXES)
    }
    for key in original_media_env:
        os.environ.pop(key, None)

    with tempfile.TemporaryDirectory(prefix="ozma-media-m0-") as temp_dir:
        tmp = Path(temp_dir)
        previous = Path.cwd()
        os.chdir(tmp)
        try:
            index = MediaIndex(tmp / "catalog.sqlite")
            index.sync("jellyfin", "viewer:alice", [
                ProviderMediaItem(
                    "jellyfin", "item-example-1", "viewer:alice", "Example Movie", "movie", "rev-1", {},
                    provider_ids={"Tmdb": "123"},
                ),
                ProviderMediaItem(
                    "jellyfin", "item-private-2", "viewer:alice", "Private Sample", "movie", "rev-1", {},
                    provider_ids={"Tmdb": "456"},
                ),
            ], completed=True, cursor="fixture-cursor")
            index.sync("ozma-local", "viewer:alice", [
                ProviderMediaItem(
                    "ozma-local", "native-item-3", "viewer:alice", "Native Sample", "movie",
                    "sha256-native-r1", {"Name": "Native Sample"}, provider_ids={},
                ),
            ], completed=True, cursor="native-fixture-cursor")
            artwork = b"synthetic-jpeg-artwork"
            artwork_digest = hashlib.sha256(artwork).hexdigest()
            artwork_root = tmp / "artwork"
            artwork_file = artwork_root / artwork_digest[:2] / f"{artwork_digest}.jpg"
            artwork_file.parent.mkdir(parents=True, mode=0o700)
            artwork_file.write_bytes(artwork)
            artwork_root.chmod(0o700)
            artwork_file.parent.chmod(0o700)
            def artwork_lookup(scope, entity_type, entity_id, image_type, image_index):
                if (scope, entity_type, entity_id, image_type, image_index) == (
                    "viewer:alice", "item", "item-example-1", "Primary", 0,
                ):
                    return {
                        "relative_path": f"{artwork_digest[:2]}/{artwork_digest}.jpg",
                        "content_type": "image/jpeg", "size_bytes": len(artwork),
                        "sha256": artwork_digest,
                    }
                return None
            index.get_migration_artwork = artwork_lookup
            old_artwork_root = os.environ.get("OZMA_MEDIA_ARTWORK_ROOT")
            os.environ["OZMA_MEDIA_ARTWORK_ROOT"] = str(artwork_root)
            source_root = tmp / "media-source"
            source_root.mkdir(mode=0o700)
            media_path = source_root / "fixture.mp4"
            media_content = bytes(range(256)) * 128
            media_path.write_bytes(media_content)
            hls_media_path = source_root / "hls-fixture.mp4"
            ffmpeg = shutil.which("ffmpeg")
            if not ffmpeg:
                raise RuntimeError("M0 HLS route capture requires ffmpeg on PATH.")
            subprocess.run([
                ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error", "-y",
                "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=2:duration=2",
                "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=2",
                "-shortest", "-c:v", "libx264", "-threads", "1", "-preset", "ultrafast",
                "-pix_fmt", "yuv420p", "-c:a", "aac", "-movflags", "+faststart",
                str(hls_media_path),
            ], check=True, capture_output=True, timeout=20)
            hls_source_digest = hashlib.sha256(hls_media_path.read_bytes()).hexdigest()
            index.sync("jellyfin", "viewer:alice", [
                ProviderMediaItem(
                    "jellyfin", "item-example-1", "viewer:alice", "Example Movie", "movie", "rev-1",
                    {"Name": "Example Movie", "RunTimeTicks": 100_000_000,
                     "UserData": {"Played": False, "PlaybackPositionTicks": 0}},
                    provider_ids={"Tmdb": "123"},
                ),
                ProviderMediaItem(
                    "jellyfin", "item-private-2", "viewer:alice", "Private Sample", "movie", "rev-1", {},
                    provider_ids={"Tmdb": "456"},
                ),
                ProviderMediaItem(
                    "jellyfin", "item-hls-3", "viewer:alice", "HLS Fixture", "movie", "hls-rev-1",
                    {"Name": "HLS Fixture"}, provider_ids={"Tmdb": "789"},
                ),
            ], completed=True, cursor="fixture-cursor")
            catalog_item = index.get_catalog_item("viewer:alice", "jellyfin", "item-example-1")
            file_digest = hashlib.sha256(media_content).hexdigest()
            path_digest = hashlib.sha256(str(media_path.resolve()).encode()).hexdigest()
            now = datetime.now(timezone.utc)
            evidence = OfferEvidence(
                kind=OfferEvidenceKind.destination_readback, source_revision="rev-1",
                observed_at=now, reference="sanitized-m0-source", provider_item_id="item-example-1",
                content_sha256=file_digest, destination_path_sha256=path_digest,
            )
            offer = DeliveryOffer(
                offer_id="m0-offer", work_id=catalog_item["media_identity"]["work_id"],
                edition_id=catalog_item["media_identity"]["edition_id"], rendition_id="source",
                provider="jellyfin", provider_item_id="item-example-1", principal_scope="viewer:alice",
                source_revision="rev-1", readiness=OfferReadiness.ready, observed_at=now,
                width=640, height=360, video_codec="h264", verified_readiness_evidence=evidence,
            )
            grant = OfferGrant(
                grant_id="m0-grant", offer_id=offer.offer_id, principal_scope="viewer:alice",
                permissions=frozenset({"playback.read"}),
            )
            index.put_delivery_offer(offer)
            index.put_offer_grant(grant)
            hls_catalog_item = index.get_catalog_item("viewer:alice", "jellyfin", "item-hls-3")
            hls_path_digest = hashlib.sha256(str(hls_media_path.resolve()).encode()).hexdigest()
            hls_evidence = OfferEvidence(
                kind=OfferEvidenceKind.destination_readback, source_revision="hls-rev-1",
                observed_at=now, reference="sanitized-m0-hls-source", provider_item_id="item-hls-3",
                content_sha256=hls_source_digest, destination_path_sha256=hls_path_digest,
            )
            hls_offer = DeliveryOffer(
                offer_id="m0-hls-offer", work_id=hls_catalog_item["media_identity"]["work_id"],
                edition_id=hls_catalog_item["media_identity"]["edition_id"], rendition_id="source",
                provider="jellyfin", provider_item_id="item-hls-3", principal_scope="viewer:alice",
                source_revision="hls-rev-1", readiness=OfferReadiness.ready, observed_at=now,
                width=320, height=240, video_codec="h264", verified_readiness_evidence=hls_evidence,
            )
            hls_grant = OfferGrant(
                grant_id="m0-hls-grant", offer_id=hls_offer.offer_id,
                principal_scope="viewer:alice", permissions=frozenset({"playback.read"}),
            )
            index.put_delivery_offer(hls_offer)
            index.put_offer_grant(hls_grant)
            class LocalAdapter:
                def __init__(self):
                    self.unavailable_item_ids = set()

                async def resolve_local_item_path(self, *, item_id, allowed_roots):
                    if source_root not in allowed_roots:
                        raise ValueError("synthetic source mapping mismatch")
                    if item_id in self.unavailable_item_ids:
                        raise OSError("synthetic provider source is unavailable")
                    paths = {"item-example-1": media_path, "item-hls-3": hls_media_path}
                    if item_id not in paths:
                        raise ValueError("synthetic source mapping mismatch")
                    return paths[item_id]
            presentation = MediaPresentationFormat(
                container="mp4", duration_ms=10_000,
                video=VideoFormat(codec="h264", width=640, height=360, hdr=False),
                audio_tracks=[AudioFormat(codec="aac", stream_index=1, channels=2)],
            )
            source_probe = routing.probe.probe_local_file
            routing.probe.probe_local_file = lambda path: (
                presentation if Path(path).resolve() == media_path.resolve() else source_probe(path)
            )
            for module_name in ("media_hls", "controller.media_hls"):
                module = sys.modules.get(module_name)
                if module is not None:
                    module.probe_local_file = routing.probe.probe_local_file
            keypair = IdentityKeyPair.generate()
            state = AppState(node_token_store_path=tmp / "node_tokens.json")
            users = UserManager(tmp / "users.json")
            viewer = users.create_user("fixture-viewer", "Fixture Viewer", password="fixture-password")
            compat = JellyfinCompatibilityRuntime(user_manager=users, database_path=tmp / "compat.sqlite3")
            app = build_app(
                state, ScenarioManager(tmp / "scenarios.json", state),
                streams=StreamManager(state, static_dir=tmp / "streams"),
                auth_config=AuthConfig(enabled=True), jwt_keypair=keypair,
                user_manager=users, jellyfin_compat_runtime=compat,
            )
            local_adapter = LocalAdapter()
            app.state.media_catalog_runtime = (index, local_adapter, "viewer:alice", viewer.id)
            app.state.media_index = index
            media_router = MediaRouter(MediaRouterConfig(
                kodi_url="http://kodi.invalid", kodi_user="fixture", kodi_password="fixture",
                jellyfin_url="http://jellyfin.invalid", jellyfin_api_key="fixture", jellyfin_user_id="fixture-viewer",
            ))
            actual_search_with_status = media_router.search_with_status
            actual_search_jellyfin = media_router.search_jellyfin
            actual_kodi = media_router._kodi
            async def fixture_search(_query, kind="auto", limit=10):
                return [MediaItem("provider-item", "Solaris", 1972, "movie", "jellyfin")], ["kodi"]
            async def fixture_health():
                return {
                    "enabled": True, "kodi_enabled": True, "jellyfin_enabled": True,
                    "kodi": {"ok": False, "url": "http://private.invalid"},
                    "jellyfin": {"ok": True, "url": "http://private.invalid"},
                }
            media_router.search_with_status = fixture_search
            media_router.health = fixture_health
            async def ambiguous_play(query, kind="auto", target=None, profile=None, mode="play"):
                return {
                    "ok": False, "reply": "I found more than one match for Solaris. Please specify the movie or show.",
                    "intent": "media.play", "ambiguous": True,
                    "candidates": [
                        MediaItem("edition-a", "Solaris", 1972, "movie", "kodi").to_dict(),
                        MediaItem("edition-b", "Solaris", 1972, "movie", "kodi").to_dict(),
                    ],
                }
            media_router.play = ambiguous_play
            app.state.media_router_runtime = (media_router, viewer.id)
            alice = create_jwt(keypair, ["read"], subject=viewer.id)
            bob = create_jwt(keypair, ["read"], subject="bob")
            bob_write = create_jwt(keypair, ["read", "write"], subject="bob")
            write_token = create_jwt(keypair, ["read", "write"], subject=viewer.id)
            admin_token = create_jwt(keypair, ["admin"], subject=viewer.id)
            acquisition_at = datetime(2026, 12, 15, 13, tzinfo=timezone.utc)
            api_acquisition = AcquisitionRecord(
                acquisition_id="api-acquisition-alice-1",
                idempotency_key="api-acquisition-alice-work-123",
                principal_scope=f"user:{viewer.id}",
                work_id="movie:tmdb:123", provider="seerr",
                state=AcquisitionState.submitting,
                created_at=acquisition_at, updated_at=acquisition_at,
            )
            _, acquisition_created = index.begin_acquisition(api_acquisition)
            if not acquisition_created:
                raise RuntimeError("synthetic Alice acquisition fixture was not created")
            index.transition_acquisition(
                api_acquisition.acquisition_id, api_acquisition.principal_scope,
                AcquisitionState.accepted,
                provider_request_id="fixture-request-123",
                evidence="synthetic Seerr acceptance readback",
                at=acquisition_at + timedelta(seconds=1),
            )
            cases = []
            def append_compat_case(
                case_id, route, request_record, response,
                principal="media-browser-viewer",
            ):
                content_type = response.headers.get("content-type", "")
                if response.content and "json" in content_type:
                    response_record = {"status": response.status_code, "json": _scrub(response.json())}
                elif response.content:
                    response_record = {
                        "status": response.status_code,
                        "binary": {"size_bytes": len(response.content),
                                   "sha256": hashlib.sha256(response.content).hexdigest(),
                                   "content_type": content_type},
                    }
                else:
                    response_record = {"status": response.status_code}
                cases.append({
                    "id": case_id, "route": route, "principal": principal,
                    "request": request_record, "response": response_record,
                })
            def append_compat_hls_case(case_id, route, request_record, response):
                append_compat_case(case_id, route, request_record, response)
                content_type = response.headers.get("content-type", "")
                if "mpegurl" not in content_type.casefold():
                    return
                normalized = response.text
                normalized = re.sub(
                    r"(?<=/Videos/)[0-9a-f-]{36}(?=/hls/)", "<item-id>", normalized,
                )
                normalized = re.sub(
                    r"(?<=/hls/)[0-9a-f-]{36}/[0-9a-f]{32}/",
                    "<play-session>/<hls-session>/", normalized,
                )
                normalized = re.sub(r"(?i)(api_key=)[^&\s]+", r"\1<ticket>", normalized)
                normalized = re.sub(
                    r"(?i)(PlaySessionId=)[^&\s]+", r"\1<play-session>", normalized,
                )
                encoded = normalized.encode("utf-8")
                cases[-1]["response"] = {
                    "status": response.status_code,
                    "playlist": {
                        "content_type": content_type,
                        "normalized_utf8": normalized,
                        "normalized_size_bytes": len(encoded),
                        "normalized_sha256": hashlib.sha256(encoded).hexdigest(),
                    },
                }
            def append_public_auth_case(case_id, method, route_path, request_record, response, principal):
                body = response.json() if response.content and "json" in response.headers.get("content-type", "") else None
                if isinstance(body, dict):
                    body = {key: value for key, value in body.items() if key != "AccessToken"}
                cases.append({
                    "id": case_id, "route": f"{method} {route_path}", "principal": principal,
                    "request": request_record,
                    "response": {"status": response.status_code,
                                 **({"json": _scrub(body)} if body is not None else {})},
                })
            def append_api_case(case_id, route, request_record, response, principal="viewer:alice"):
                content_type = response.headers.get("content-type", "")
                if response.content and "json" in content_type:
                    response_record = {"status": response.status_code, "json": _scrub(response.json())}
                elif response.content:
                    response_record = {
                        "status": response.status_code,
                        "binary": {"size_bytes": len(response.content),
                                   "sha256": hashlib.sha256(response.content).hexdigest(),
                                   "content_type": content_type},
                    }
                else:
                    response_record = {"status": response.status_code}
                cases.append({
                    "id": case_id, "route": route, "principal": principal,
                    "request": _scrub(request_record), "response": response_record,
                })
            with TestClient(app, raise_server_exceptions=False) as client:
                # Set this only after FastAPI lifespan startup. The app's
                # optional deployed runtime requires index/scope settings;
                # this capture injects its isolated runtime directly.
                os.environ["OZMA_MEDIA_SOURCE_ROOTS"] = json.dumps([str(source_root)])
                placement_destination = tmp / "placement-destination"
                placement_staging = tmp / "placement-staging"
                hls_root = tmp / "hls-packages"
                placement_destination.mkdir(mode=0o700)
                placement_staging.mkdir(mode=0o700)
                hls_root.mkdir(mode=0o700)
                os.environ["OZMA_MEDIA_PLACEMENT_DESTINATION_ROOT"] = str(placement_destination)
                os.environ["OZMA_MEDIA_PLACEMENT_STAGING_ROOT"] = str(placement_staging)
                os.environ["OZMA_MEDIA_PLACEMENT_SOURCE_ROOTS"] = str(source_root)
                os.environ["OZMA_MEDIA_PLACEMENT_CAPACITY_BYTES"] = "1048576"
                os.environ["OZMA_MEDIA_HLS_ROOT"] = str(hls_root)
                os.environ["OZMA_MEDIA_HLS_VIDEO_ENCODER"] = "libx264"
                for case_id, principal, token, query in (
                    ("catalog.matching-principal", "alice", alice, "Example"),
                    ("catalog.other-principal-denied", "bob", bob, "Example"),
                ):
                    response = client.get(
                        "/api/v1/media/catalog/search", params={"q": query},
                        headers={"Authorization": f"Bearer {token}"},
                    )
                    cases.append({
                        "id": case_id,
                        "route": "GET /api/v1/media/catalog/search",
                        "principal": principal,
                        "request": {"query": {"q": query}},
                        "response": {"status": response.status_code, "json": _scrub(response.json())},
                    })
                api_catalog_requests = [
                    ("catalog.browse", "GET", "/api/v1/media/catalog/browse", {"limit": 10}),
                    ("catalog.collections", "GET", "/api/v1/media/catalog/collections", {"limit": 10}),
                    ("catalog.missing-collection-page", "GET", "/api/v1/media/catalog/collections/{collection_id}/members", {"offset": 0, "limit": 10}, "/api/v1/media/catalog/collections/absent/members"),
                    ("catalog.identity-candidates", "GET", "/api/v1/media/catalog/identity-candidates/{media_type}/{namespace}/{external_id}", None, "/api/v1/media/catalog/identity-candidates/movie/tmdb/123"),
                    ("catalog.item-detail", "GET", "/api/v1/media/catalog/items/{provider}/{provider_item_id}", None, "/api/v1/media/catalog/items/jellyfin/item-example-1"),
                    ("catalog.artwork", "GET", "/api/v1/media/catalog/artwork/{entity_type}/{entity_id}/{image_type}/{image_index}", None, "/api/v1/media/catalog/artwork/item/item-example-1/Primary/0"),
                ]
                for entry in api_catalog_requests:
                    case_id, method, route, params, *path_override = entry
                    path = path_override[0] if path_override else route
                    response = client.request(method, path, params=params, headers={"Authorization": f"Bearer {alice}"})
                    body = response.json() if response.content and "json" in response.headers.get("content-type", "") else None
                    response_body = (
                        {"json": _scrub(body)} if body is not None else
                        {"binary": {"size_bytes": len(response.content), "sha256": hashlib.sha256(response.content).hexdigest(),
                                    "content_type": response.headers.get("content-type", "")}} if response.content else {}
                    )
                    cases.append({
                        "id": case_id, "route": f"{method} {route}", "principal": "viewer:alice",
                        "request": {"query": params} if params else {},
                        "response": {"status": response.status_code, **response_body},
                    })
                for entry in api_catalog_requests:
                    case_id, method, route, params, *path_override = entry
                    path = path_override[0] if path_override else route
                    response = client.request(
                        method, path, params=params,
                        headers={"Authorization": f"Bearer {bob}"},
                    )
                    append_api_case(
                        f"{case_id}.other-principal-denied", f"{method} {route}",
                        {"query": params} if params else {}, response, principal="user:bob",
                    )
                metadata_body = {
                    "expected_source_revision": "rev-1",
                    "overrides": {"Overview": "Sanitized local synopsis", "Tags": ["fixture"]},
                }
                metadata_path = "/api/v1/media/catalog/items/jellyfin/item-example-1/metadata"
                metadata_response = client.put(
                    metadata_path, json=metadata_body,
                    headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case(
                    "catalog.metadata-update",
                    "PUT /api/v1/media/catalog/items/{provider}/{provider_item_id}/metadata",
                    {"path": {"provider": "jellyfin", "provider_item_id": "item-example-1"},
                     "json": metadata_body}, metadata_response,
                )
                metadata_denied = client.put(
                    metadata_path, json=metadata_body,
                    headers={"Authorization": f"Bearer {bob_write}"},
                )
                append_api_case(
                    "catalog.metadata-update-other-principal-denied",
                    "PUT /api/v1/media/catalog/items/{provider}/{provider_item_id}/metadata",
                    {"path": {"provider": "jellyfin", "provider_item_id": "item-example-1"},
                     "json": metadata_body}, metadata_denied, principal="user:bob",
                )
                identity_body = {
                    "expected_source_revision": "sha256-native-r1",
                    "namespace": "tmdb", "external_id": "789",
                }
                identity_path = "/api/v1/media/catalog/items/ozma-local/native-item-3/identity"
                identity_response = client.put(
                    identity_path, json=identity_body,
                    headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case(
                    "catalog.identity-review",
                    "PUT /api/v1/media/catalog/items/{provider}/{provider_item_id}/identity",
                    {"path": {"provider": "ozma-local", "provider_item_id": "native-item-3"},
                     "json": identity_body}, identity_response,
                )
                identity_denied = client.put(
                    identity_path, json=identity_body,
                    headers={"Authorization": f"Bearer {bob_write}"},
                )
                append_api_case(
                    "catalog.identity-review-other-principal-denied",
                    "PUT /api/v1/media/catalog/items/{provider}/{provider_item_id}/identity",
                    {"path": {"provider": "ozma-local", "provider_item_id": "native-item-3"},
                     "json": identity_body}, identity_denied, principal="user:bob",
                )
                read_headers = {"Authorization": f"Bearer {alice}"}
                admin_headers = {"Authorization": f"Bearer {admin_token}"}
                api_reads = [
                    ("media.catalog-library-access", "GET", "/api/v1/media/catalog/library-access", None, read_headers, None),
                    ("media.acquisitions", "GET", "/api/v1/media/acquisitions", {"work_id": "movie:tmdb:123"}, read_headers, None),
                    ("media.offer-selection", "GET", "/api/v1/media/offers/select", {"work_id": "movie:tmdb:123"}, read_headers, None),
                    ("media.offer-tracks", "GET", "/api/v1/media/offers/{offer_id}/tracks", None, read_headers, "/api/v1/media/offers/m0-offer/tracks"),
                    ("media.progress-read", "GET", "/api/v1/media/progress", {"work_id": catalog_item["media_identity"]["work_id"], "edition_id": catalog_item["media_identity"]["edition_id"], "provider_item_id": "item-example-1"}, read_headers, None),
                    ("media.placement-jobs", "GET", "/api/v1/media/placement-jobs", {"limit": 10}, read_headers, None),
                    ("media.placement-policies", "GET", "/api/v1/media/placement-policies", None, read_headers, None),
                    ("media.optimization-policies", "GET", "/api/v1/media/optimization-policies", None, read_headers, None),
                    ("media.workflow-jobs", "GET", "/api/v1/media/workflows/jobs", {"limit": 10}, read_headers, None),
                    ("media.workflow-job-missing", "GET", "/api/v1/media/workflows/jobs/{job_id}", None, read_headers,
                     "/api/v1/media/workflows/jobs/missing-fixture-job"),
                    ("media.router-search", "GET", "/api/v1/media/search", {"query": "Solaris", "kind": "movie"}, read_headers, None),
                    ("media.router-health", "GET", "/api/v1/media/health", None, admin_headers, None),
                ]
                for case_id, method, route, params, headers, path_override in api_reads:
                    path = path_override or route
                    response = client.request(method, path, params=params, headers=headers)
                    append_api_case(case_id, f"{method} {route}", {"query": params} if params else {}, response,
                                    principal="administrator" if headers is admin_headers else "viewer:alice")
                healthy_search = media_router.search_with_status
                async def failed_search(_query, kind="auto", limit=10):
                    raise RuntimeError("synthetic provider failure with private detail")
                media_router.search_with_status = failed_search
                failed_search_response = client.get(
                    "/api/v1/media/search", params={"query": "Solaris", "kind": "movie"},
                    headers=read_headers,
                )
                if (
                    failed_search_response.status_code != 502
                    or "private detail" in failed_search_response.text
                    or failed_search_response.json().get("detail") != "Media search failed"
                ):
                    raise RuntimeError("whole-provider search failure was not sanitized")
                append_api_case(
                    "media.router-search-provider-failure", "GET /api/v1/media/search",
                    {"query": {"query": "Solaris", "kind": "movie"},
                     "provider": "synthetic-provider-failure"}, failed_search_response,
                )
                media_router.search_with_status = healthy_search
                async def failed_jellyfin_search(_query, kind="auto", limit=10):
                    raise MediaRouterError("synthetic Jellyfin transport failure with private detail")
                async def healthy_kodi_search(method, _params):
                    if method == "VideoLibrary.GetMovies":
                        return {"movies": [{"movieid": 44, "title": "Solaris", "year": 1972}]}
                    return {"tvshows": []}
                media_router.search_with_status = actual_search_with_status
                media_router.search_jellyfin = failed_jellyfin_search
                media_router._kodi = healthy_kodi_search
                partial_search_response = client.get(
                    "/api/v1/media/search", params={"query": "Solaris", "kind": "movie"},
                    headers=read_headers,
                )
                partial_search_body = partial_search_response.json()
                if (
                    partial_search_response.status_code != 200
                    or partial_search_body.get("complete") is not False
                    or partial_search_body.get("unavailable_providers") != ["jellyfin"]
                    or not any(
                        item.get("source") == "kodi" and item.get("title") == "Solaris"
                        for item in partial_search_body.get("items", [])
                    )
                    or "private detail" in partial_search_response.text
                ):
                    raise RuntimeError("partial provider search did not preserve the healthy Kodi result")
                append_api_case(
                    "media.router-search-partial-provider-failure", "GET /api/v1/media/search",
                    {"query": {"query": "Solaris", "kind": "movie"},
                     "providers": {"jellyfin": "synthetic-failure", "kodi": "synthetic-result"}},
                    partial_search_response,
                )
                media_router.search_jellyfin = actual_search_jellyfin
                media_router._kodi = actual_kodi
                media_router.search_with_status = healthy_search
                bob_acquisitions = client.get(
                    "/api/v1/media/acquisitions", params={"work_id": "movie:tmdb:123"},
                    headers={"Authorization": f"Bearer {bob}"},
                )
                append_api_case(
                    "media.acquisitions-other-principal-isolated",
                    "GET /api/v1/media/acquisitions",
                    {"query": {"work_id": "movie:tmdb:123"}},
                    bob_acquisitions, principal="user:bob",
                )
                bound_media_reads = [
                    ("media.catalog-library-access-other-principal-denied",
                     "GET /api/v1/media/catalog/library-access", None, None),
                    ("media.offer-selection-other-principal-denied",
                     "GET /api/v1/media/offers/select", {"work_id": "movie:tmdb:123"}, None),
                    ("media.offer-tracks-other-principal-denied",
                     "GET /api/v1/media/offers/{offer_id}/tracks", None,
                     "/api/v1/media/offers/m0-offer/tracks"),
                    ("media.progress-read-other-principal-denied",
                     "GET /api/v1/media/progress", {
                         "work_id": catalog_item["media_identity"]["work_id"],
                         "edition_id": catalog_item["media_identity"]["edition_id"],
                         "provider_item_id": "item-example-1",
                     }, None),
                    ("media.placement-jobs-other-principal-denied",
                     "GET /api/v1/media/placement-jobs", {"limit": 10}, None),
                    ("media.placement-policies-other-principal-denied",
                     "GET /api/v1/media/placement-policies", None, None),
                    ("media.optimization-policies-other-principal-denied",
                     "GET /api/v1/media/optimization-policies", None, None),
                ]
                for case_id, route, params, path_override in bound_media_reads:
                    response = client.get(
                        path_override or "/".join(route.split(" ", 1)[1].split("/")[:]),
                        params=params, headers={"Authorization": f"Bearer {bob}"},
                    )
                    append_api_case(
                        case_id, route,
                        {"query": params} if params else {},
                        response, principal="user:bob",
                    )
                async def fixture_control(action, *, target=None, position_seconds=None, **_grant):
                    return {
                        "ok": True, "action": action, "target": target,
                        "position_seconds": position_seconds, "confirmation": "synthetic-provider",
                    }
                media_router.control = fixture_control
                control_body = {"action": "pause", "target": "fixture-kodi"}
                control_response = client.post(
                    "/api/v1/media/control", json=control_body,
                    headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case(
                    "media.control-confirmed-by-fake-provider", "POST /api/v1/media/control",
                    {"json": control_body, "provider": "synthetic-kodi"}, control_response,
                )
                control_denied = client.post(
                    "/api/v1/media/control", json=control_body,
                    headers={"Authorization": f"Bearer {bob_write}"},
                )
                append_api_case(
                    "media.control-other-principal-denied", "POST /api/v1/media/control",
                    {"json": control_body}, control_denied, principal="user:bob",
                )
                optimization_body = {
                    "minimum_savings_fraction": 0.2, "minimum_mean_vmaf": 90,
                    "max_jobs_per_run": 2, "enabled": False,
                }
                optimization_response = client.put(
                    "/api/v1/media/optimization-policies/fixture-optimization",
                    json=optimization_body, headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case(
                    "media.optimization-policy-write",
                    "PUT /api/v1/media/optimization-policies/{policy_id}",
                    {"path": {"policy_id": "fixture-optimization"}, "json": optimization_body},
                    optimization_response,
                )
                optimization_denied = client.put(
                    "/api/v1/media/optimization-policies/fixture-optimization",
                    json=optimization_body, headers={"Authorization": f"Bearer {bob_write}"},
                )
                append_api_case(
                    "media.optimization-policy-other-principal-denied",
                    "PUT /api/v1/media/optimization-policies/{policy_id}",
                    {"path": {"policy_id": "fixture-optimization"}, "json": optimization_body},
                    optimization_denied, principal="user:bob",
                )
                placement_body = {
                    "selected_series_provider_item_id": "fixture-series",
                    "pinned_movie_work_ids": ["movie:tmdb:123"], "max_height": 720,
                    "max_bytes_per_item": 500000, "minimum_free_bytes": 1024,
                    "enabled": False,
                }
                placement_response = client.put(
                    "/api/v1/media/placement-policies/fixture-placement",
                    json=placement_body, headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case(
                    "media.placement-policy-write",
                    "PUT /api/v1/media/placement-policies/{policy_id}",
                    {"path": {"policy_id": "fixture-placement"}, "json": placement_body},
                    placement_response,
                )
                placement_denied = client.put(
                    "/api/v1/media/placement-policies/fixture-placement",
                    json=placement_body, headers={"Authorization": f"Bearer {bob_write}"},
                )
                append_api_case(
                    "media.placement-policy-other-principal-denied",
                    "PUT /api/v1/media/placement-policies/{policy_id}",
                    {"path": {"policy_id": "fixture-placement"}, "json": placement_body},
                    placement_denied, principal="user:bob",
                )
                placement_cancel_path = "/api/v1/media/placement-jobs/missing-fixture-job/cancel"
                placement_cancel = client.post(
                    placement_cancel_path, headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case(
                    "media.placement-job-cancel-missing",
                    "POST /api/v1/media/placement-jobs/{job_id}/cancel",
                    {"path": {"job_id": "missing-fixture-job"}}, placement_cancel,
                )
                hls_missing_id = "a" * 32
                hls_asset_path = f"/api/v1/media/hls/{hls_missing_id}/master.m3u8"
                hls_asset = client.get(hls_asset_path, headers=read_headers)
                append_api_case(
                    "media.hls-asset-missing-session",
                    "GET /api/v1/media/hls/{session_id}/{asset_path}",
                    {"path": {"session_id": "a" * 32, "asset_path": "master.m3u8"}}, hls_asset,
                )
                hls_close_id = "b" * 32
                hls_close = client.delete(
                    f"/api/v1/media/hls/{hls_close_id}",
                    headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case(
                    "media.hls-close-missing-session", "DELETE /api/v1/media/hls/{session_id}",
                    {"path": {"session_id": "b" * 32}}, hls_close,
                )
                hls_create = client.post(
                    "/api/v1/media/offers/missing-fixture-offer/hls",
                    headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case(
                    "media.hls-create-missing-offer", "POST /api/v1/media/offers/{offer_id}/hls",
                    {"path": {"offer_id": "missing-fixture-offer"}}, hls_create,
                )
                hls_created = client.post(
                    f"/api/v1/media/offers/{hls_offer.offer_id}/hls",
                    headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case(
                    "media.hls-create-authorized-session",
                    "POST /api/v1/media/offers/{offer_id}/hls",
                    {"path": {"offer_id": hls_offer.offer_id}}, hls_created,
                )
                if hls_created.status_code != 201:
                    raise RuntimeError(f"synthetic authorized HLS creation failed: {hls_created.status_code}")
                hls_create_denied = client.post(
                    f"/api/v1/media/offers/{hls_offer.offer_id}/hls",
                    headers={"Authorization": f"Bearer {bob_write}"},
                )
                append_api_case(
                    "media.hls-create-other-principal-denied",
                    "POST /api/v1/media/offers/{offer_id}/hls",
                    {"path": {"offer_id": hls_offer.offer_id}}, hls_create_denied,
                    principal="user:bob",
                )
                hls_document = hls_created.json()
                hls_session_id = hls_document["session_id"]
                hls_close_denied = client.delete(
                    f"/api/v1/media/hls/{hls_session_id}",
                    headers={"Authorization": f"Bearer {bob_write}"},
                )
                append_api_case(
                    "media.hls-close-other-principal-denied",
                    "DELETE /api/v1/media/hls/{session_id}",
                    {"path": {"session_id": "{session_id}"}}, hls_close_denied,
                    principal="user:bob",
                )
                if hls_close_denied.status_code != 403:
                    raise RuntimeError("another viewer could close Alice's HLS session")
                hls_master = client.get(
                    hls_document["master_url"], headers=read_headers,
                )
                append_api_case(
                    "media.hls-master-authorized",
                    "GET /api/v1/media/hls/{session_id}/{asset_path}",
                    {"path": {"session_id": "{session_id}", "asset_path": "master.m3u8"}},
                    hls_master,
                )
                if hls_master.status_code != 200:
                    raise RuntimeError("authorized HLS master playlist was not served")
                hls_variant = hls_document["variants"][0]
                hls_variant_url = hls_variant["playlist_url"]
                hls_variant_response = client.get(hls_variant_url, headers=read_headers)
                variant_asset = urlsplit(hls_variant_url).path.split(f"/hls/{hls_session_id}/", 1)[1]
                append_api_case(
                    "media.hls-variant-authorized",
                    "GET /api/v1/media/hls/{session_id}/{asset_path}",
                    {"path": {"session_id": "{session_id}", "asset_path": variant_asset}},
                    hls_variant_response,
                )
                if hls_variant_response.status_code != 200:
                    raise RuntimeError("authorized HLS variant playlist was not served")
                segment_name = next(
                    line.strip() for line in hls_variant_response.text.splitlines()
                    if line.strip() and not line.startswith("#")
                )
                segment_asset = f"{hls_variant['name']}/{segment_name}"
                segment_path = f"/api/v1/media/hls/{hls_session_id}/{segment_asset}"
                hls_segment = client.get(segment_path, headers=read_headers)
                append_api_case(
                    "media.hls-segment-authorized",
                    "GET /api/v1/media/hls/{session_id}/{asset_path}",
                    {"path": {"session_id": "{session_id}", "asset_path": segment_asset}},
                    hls_segment,
                )
                if hls_segment.status_code != 200 or not hls_segment.content:
                    raise RuntimeError("authorized HLS segment delivery failed")
                hls_segment_denied = client.get(
                    segment_path, headers={"Authorization": f"Bearer {bob}"},
                )
                append_api_case(
                    "media.hls-segment-other-principal-denied",
                    "GET /api/v1/media/hls/{session_id}/{asset_path}",
                    {"path": {"session_id": "{session_id}", "asset_path": segment_asset}},
                    hls_segment_denied, principal="user:bob",
                )
                hls_close_success = client.delete(
                    f"/api/v1/media/hls/{hls_session_id}",
                    headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case(
                    "media.hls-close-authorized-session",
                    "DELETE /api/v1/media/hls/{session_id}",
                    {"path": {"session_id": "{session_id}"}}, hls_close_success,
                )
                if hls_close_success.status_code != 204:
                    raise RuntimeError("authorized HLS session did not close")
                hls_after_close = client.get(
                    segment_path, headers=read_headers,
                )
                append_api_case(
                    "media.hls-segment-denied-after-close",
                    "GET /api/v1/media/hls/{session_id}/{asset_path}",
                    {"path": {"session_id": "{session_id}", "asset_path": segment_asset}},
                    hls_after_close,
                )
                if hls_after_close.status_code != 404:
                    raise RuntimeError("closed HLS session still served its segment")
                if (hls_root / hls_session_id).exists():
                    raise RuntimeError("closed HLS package remained on disk")
                offer_play = client.post(
                    "/api/v1/media/offers/missing-fixture-offer/play",
                    json={},
                    headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case(
                    "media.offer-play-missing-offer", "POST /api/v1/media/offers/{offer_id}/play",
                    {"path": {"offer_id": "missing-fixture-offer"}, "json": {}}, offer_play,
                )
                workflow_body = {
                    "workflow": {
                        "version": 1, "workflow_id": "fixture-provider-capture",
                        "revision": "rev-1", "principal_scope": f"user:{viewer.id}",
                        "capture_kind": "provider_capture",
                        "bindings": [{
                            "binding_id": "provider", "provider": "seerr",
                            "resource_id": "provider:seerr", "scopes": ["media:request"],
                            "credential_ref": None,
                        }, {
                            "binding_id": "worker", "provider": "ffmpeg",
                            "resource_id": "worker:fixture", "scopes": ["media:process"],
                            "credential_ref": None,
                        }],
                        "steps": [{
                            "step_id": "capture", "kind": "capture", "action": "request_media",
                            "input_step_ids": [], "binding_id": "provider",
                            "required_scopes": ["media:request"], "max_input_bytes": 0,
                            "max_output_bytes": 1024, "max_runtime_seconds": 30, "config": {},
                            "sharing_policy_ref": None,
                        }, {
                            "step_id": "process", "kind": "process", "action": "remux",
                            "input_step_ids": ["capture"], "binding_id": "worker",
                            "required_scopes": ["media:process"], "max_input_bytes": 1024,
                            "max_output_bytes": 1024, "max_runtime_seconds": 30, "config": {},
                            "sharing_policy_ref": None,
                        }, {
                            "step_id": "index", "kind": "index", "action": "publish_asset",
                            "input_step_ids": ["process"], "binding_id": None,
                            "required_scopes": [], "max_input_bytes": 0, "max_output_bytes": 0,
                            "max_runtime_seconds": 0, "config": {}, "sharing_policy_ref": None,
                        }, {
                            "step_id": "share", "kind": "sharing", "action": "evaluate_policy",
                            "input_step_ids": ["index"], "binding_id": None,
                            "required_scopes": [], "max_input_bytes": 0, "max_output_bytes": 0,
                            "max_runtime_seconds": 0, "config": {},
                            "sharing_policy_ref": "policy://fixture/media",
                        }, {
                            "step_id": "serve", "kind": "serve", "action": "publish_offer",
                            "input_step_ids": ["share"], "binding_id": None,
                            "required_scopes": [], "max_input_bytes": 0, "max_output_bytes": 0,
                            "max_runtime_seconds": 0, "config": {}, "sharing_policy_ref": None,
                        }],
                    },
                    "trigger_key": "fixture:provider-request",
                }
                workflow_created = client.post(
                    "/api/v1/media/workflows/jobs", json=workflow_body,
                    headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case(
                    "media.workflow-job-create", "POST /api/v1/media/workflows/jobs",
                    {"json": workflow_body}, workflow_created,
                )
                if workflow_created.status_code == 202:
                    workflow_job_id = workflow_created.json()["job"]["job_id"]
                    workflow_detail = client.get(
                        f"/api/v1/media/workflows/jobs/{workflow_job_id}", headers=read_headers,
                    )
                    append_api_case(
                        "media.workflow-job-readback", "GET /api/v1/media/workflows/jobs/{job_id}",
                        {"path": {"job_id": workflow_job_id}}, workflow_detail,
                    )
                    workflow_dispatch = client.post(
                        f"/api/v1/media/workflows/jobs/{workflow_job_id}/dispatch",
                        headers={"Authorization": f"Bearer {write_token}"},
                    )
                    append_api_case(
                        "media.workflow-dispatch-unconfigured",
                        "POST /api/v1/media/workflows/jobs/{job_id}/dispatch",
                        {"path": {"job_id": workflow_job_id}}, workflow_dispatch,
                    )
                    workflow_resume = client.post(
                        f"/api/v1/media/workflows/jobs/{workflow_job_id}/resume",
                        headers={"Authorization": f"Bearer {write_token}"},
                    )
                    append_api_case(
                        "media.workflow-resume-unconfigured",
                        "POST /api/v1/media/workflows/jobs/{job_id}/resume",
                        {"path": {"job_id": workflow_job_id}}, workflow_resume,
                    )
                    workflow_reconsider = client.post(
                        f"/api/v1/media/workflows/jobs/{workflow_job_id}/reconsider",
                        json={"expected_revision": 0},
                        headers={"Authorization": f"Bearer {write_token}"},
                    )
                    append_api_case(
                        "media.workflow-reconsider-non-tuner",
                        "POST /api/v1/media/workflows/jobs/{job_id}/reconsider",
                        {"path": {"job_id": workflow_job_id}, "json": {"expected_revision": 0}},
                        workflow_reconsider,
                    )
                    workflow_cancel = client.post(
                        f"/api/v1/media/workflows/jobs/{workflow_job_id}/cancel",
                        headers={"Authorization": f"Bearer {write_token}"},
                    )
                    append_api_case(
                        "media.workflow-cancel-planned",
                        "POST /api/v1/media/workflows/jobs/{job_id}/cancel",
                        {"path": {"job_id": workflow_job_id}}, workflow_cancel,
                    )
                    workflow_list_after_create = client.get(
                        "/api/v1/media/workflows/jobs", params={"limit": 10}, headers=read_headers,
                    )
                    append_api_case(
                        "media.workflow-jobs-after-create", "GET /api/v1/media/workflows/jobs",
                        {"query": {"limit": 10}}, workflow_list_after_create,
                    )
                    bob_workflow_jobs = client.get(
                        "/api/v1/media/workflows/jobs", params={"limit": 10},
                        headers={"Authorization": f"Bearer {bob}"},
                    )
                    append_api_case(
                        "media.workflow-jobs-other-principal-isolated",
                        "GET /api/v1/media/workflows/jobs",
                        {"query": {"limit": 10}}, bob_workflow_jobs,
                        principal="user:bob",
                    )
                play_body = {"query": "Solaris", "kind": "movie"}
                play_response = client.post(
                    "/api/v1/media/play", json=play_body,
                    headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case("media.router-play-decision", "POST /api/v1/media/play", {"json": play_body}, play_response)
                offer_play_denied = client.post(
                    "/api/v1/media/offers/m0-offer/play", json={"target": "fixture-kodi"},
                    headers={"Authorization": f"Bearer {bob_write}"},
                )
                append_api_case(
                    "media.offer-play-other-principal-denied",
                    "POST /api/v1/media/offers/{offer_id}/play",
                    {"path": {"offer_id": "m0-offer"}, "json": {"target": "fixture-kodi"}},
                    offer_play_denied, principal="user:bob",
                )
                from controller.voice_seerr import Movie, Seerr, SeerrError
                from controller.voice_terminal import VoiceConfig
                voice_config = VoiceConfig.model_validate({
                    "nemo_origin": "http://127.0.0.1:18030",
                    "pending_movies": str(tmp / "watches.sqlite"),
                    "seerr": {"origin": "http://127.0.0.1:5055", "user_id": 7},
                    "jellyfin": {
                        "origin": "http://127.0.0.1:8096", "user_id": "fixture-viewer",
                        "display_socket": str(tmp / "mpv.sock"),
                    },
                })
                async def fixture_seerr_find(_self, query):
                    if query != "Arrival":
                        return []
                    return [Movie(329865, "Arrival", "2016")]
                Seerr.find = fixture_seerr_find
                app.state.movie_watch_runtime = (voice_config, viewer.id)
                os.environ["OZMA_SEERR_API_KEY"] = "fixture-seerr-key"
                async def failed_seerr_find(_self, _query):
                    raise SeerrError("synthetic provider failure with private detail")
                Seerr.find = failed_seerr_find
                failed_seerr_discovery = client.get(
                    "/api/v1/media/discovery/seerr", params={"q": "Arrival"}, headers=read_headers,
                )
                if (
                    failed_seerr_discovery.status_code != 503
                    or "private detail" in failed_seerr_discovery.text
                    or failed_seerr_discovery.json().get("detail") != "Seerr discovery is unavailable"
                ):
                    raise RuntimeError("Seerr provider failure was not sanitized")
                append_api_case(
                    "media.seerr-discovery-provider-failure", "GET /api/v1/media/discovery/seerr",
                    {"query": {"q": "Arrival"}, "provider": "synthetic-seerr-failure"},
                    failed_seerr_discovery,
                )
                Seerr.find = fixture_seerr_find
                seerr_discovery = client.get(
                    "/api/v1/media/discovery/seerr", params={"q": "Arrival"}, headers=read_headers,
                )
                append_api_case(
                    "media.seerr-discovery", "GET /api/v1/media/discovery/seerr",
                    {"query": {"q": "Arrival"}, "provider": "synthetic-seerr"}, seerr_discovery,
                )
                watchlist_body = {"work_id": "movie:tmdb:123", "title": "Example Movie", "media_type": "movie"}
                watchlist_added = client.post(
                    "/api/v1/media/watchlist", json=watchlist_body,
                    headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case("media.watchlist-add", "POST /api/v1/media/watchlist", {"json": watchlist_body}, watchlist_added)
                watchlist_list = client.get("/api/v1/media/watchlist", headers=read_headers)
                append_api_case("media.watchlist-list", "GET /api/v1/media/watchlist", {}, watchlist_list)
                bob_watchlist = client.get(
                    "/api/v1/media/watchlist",
                    headers={"Authorization": f"Bearer {bob}"},
                )
                append_api_case(
                    "media.watchlist-other-principal-isolated",
                    "GET /api/v1/media/watchlist", {}, bob_watchlist,
                    principal="user:bob",
                )
                watchlist_entry_id = watchlist_added.json()["entry"]["entry_id"]
                watchlist_removed = client.delete(
                    "/api/v1/media/watchlist", params={"entry_id": watchlist_entry_id},
                    headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case(
                    "media.watchlist-remove", "DELETE /api/v1/media/watchlist",
                    {"query": {"entry_id": "{entry_id}"}}, watchlist_removed,
                )
                progress_body = {"offer_id": "m0-offer", "position_ms": 2_000, "duration_ms": 10_000}
                progress_saved = client.post(
                    "/api/v1/media/progress", json=progress_body,
                    headers={"Authorization": f"Bearer {write_token}"},
                )
                append_api_case("media.progress-write", "POST /api/v1/media/progress", {"json": progress_body}, progress_saved)
                progress_denied = client.post(
                    "/api/v1/media/progress", json=progress_body,
                    headers={"Authorization": f"Bearer {bob_write}"},
                )
                append_api_case(
                    "media.progress-write-other-principal-denied",
                    "POST /api/v1/media/progress", {"json": progress_body},
                    progress_denied, principal="user:bob",
                )
                ticket_response = client.post(
                    "/api/v1/media/offers/m0-offer/content-ticket", headers=read_headers,
                )
                append_api_case(
                    "media.content-ticket", "POST /api/v1/media/offers/{offer_id}/content-ticket",
                    {}, ticket_response,
                )
                ticket_denied = client.post(
                    "/api/v1/media/offers/m0-offer/content-ticket",
                    headers={"Authorization": f"Bearer {bob}"},
                )
                append_api_case(
                    "media.content-ticket-other-principal-denied",
                    "POST /api/v1/media/offers/{offer_id}/content-ticket",
                    {"headers": {"Authorization": "Bearer <controller-jwt>"}},
                    ticket_denied, principal="user:bob",
                )
                content_path = "/api/v1/media/offers/m0-offer/content"
                ranged_content = client.get(content_path, headers={"Range": "bytes=5-15"})
                append_api_case(
                    "media.offer-content-range", "GET /api/v1/media/offers/{offer_id}/content",
                    {"headers": {"Range": "bytes=5-15"}, "cookie": "<scoped-ticket>"}, ranged_content,
                )
                content_denied = client.get(
                    content_path, headers={"Authorization": f"Bearer {bob}"},
                )
                append_api_case(
                    "media.offer-content-other-principal-denied",
                    "GET /api/v1/media/offers/{offer_id}/content",
                    {"headers": {"Authorization": "Bearer <controller-jwt>"}},
                    content_denied, principal="user:bob",
                )
                local_adapter.unavailable_item_ids.add("item-example-1")
                source_unavailable = client.get(
                    content_path, headers={"Authorization": f"Bearer {alice}"},
                )
                local_adapter.unavailable_item_ids.remove("item-example-1")
                append_api_case(
                    "media.offer-content-source-unavailable",
                    "GET /api/v1/media/offers/{offer_id}/content",
                    {"headers": {"Authorization": "Bearer <controller-jwt>"}},
                    source_unavailable,
                )
                media_path.write_bytes(b"changed media source bytes")
                changed_source = client.get(
                    content_path, headers={"Authorization": f"Bearer {alice}"},
                )
                media_path.write_bytes(media_content)
                append_api_case(
                    "media.offer-content-source-changed",
                    "GET /api/v1/media/offers/{offer_id}/content",
                    {"headers": {"Authorization": "Bearer <controller-jwt>"}},
                    changed_source,
                )
                head_content = client.head(content_path)
                append_api_case(
                    "media.offer-content-head", "HEAD /api/v1/media/offers/{offer_id}/content",
                    {"cookie": "<scoped-ticket>"}, head_content,
                )
                login = client.post(
                    "/Users/AuthenticateByName",
                    json={"Username": "fixture-viewer", "Pw": "fixture-password"},
                )
                if login.status_code != 200:
                    raise RuntimeError(f"synthetic Jellyfin-compatible login failed: {login.status_code}")
                token = login.json()["AccessToken"]
                emby_headers = {"X-Emby-Token": token}
                auth_headers = {"Authorization": jellyfin_authorization_header(token)}
                recorded_authorization_header = jellyfin_authorization_header(
                    "<media-browser-token>",
                )
                representative_values = {
                    "asset_path": "master.m3u8",
                    "hls_session_id": "a" * 32,
                    "image_index": "0",
                    "image_type": "Primary",
                    "item_id": "00000000-0000-4000-8000-000000000001",
                    "play_session_id": "00000000-0000-4000-8000-000000000002",
                    "preference_id": "usersettings",
                    "user_id": "00000000-0000-4000-8000-000000000003",
                }
                protected_compat_routes = []
                public_compat_routes = []
                for compat_route in build_jellyfin_compat_router(compat).routes:
                    route_path = getattr(compat_route, "path", None)
                    if not route_path:
                        continue
                    concrete_path = re.sub(
                        r"\{([^}:]+)(?::[^}]+)?\}",
                        lambda match: representative_values[match.group(1)], route_path,
                    )
                    for method in sorted(getattr(compat_route, "methods", ())):
                        if method in {"GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"}:
                            row = (method, route_path, concrete_path)
                            if JellyfinCompatibilityRuntime.is_protected_path(concrete_path):
                                protected_compat_routes.append(row)
                            elif JellyfinCompatibilityRuntime.is_public_path(concrete_path):
                                public_compat_routes.append(row)
                protected_compat_routes = sorted(set(protected_compat_routes))
                public_compat_routes = sorted(set(public_compat_routes))
                if len(public_compat_routes) != 13:
                    raise RuntimeError(
                        "Expected 13 public Jellyfin compatibility operations; "
                        f"found {len(public_compat_routes)}."
                    )
                dynamic_path_fallback_cases = (
                    ("item-ancestors", "GET", "GET /Items/{item_id}/Ancestors",
                     "/Items/not-a-uuid/Ancestors", None, None),
                    ("item-ancestors-emby", "GET", "GET /emby/Items/{item_id}/Ancestors",
                     "/emby/Items/not-a-uuid/Ancestors", None, None),
                    ("item-theme-media", "GET", "GET /Items/{item_id}/ThemeMedia",
                     "/Items/not-a-uuid/ThemeMedia", None, None),
                    ("item-theme-media-emby", "GET", "GET /emby/Items/{item_id}/ThemeMedia",
                     "/emby/Items/not-a-uuid/ThemeMedia", None, None),
                    ("item-similar", "GET", "GET /Items/{item_id}/Similar",
                     "/Items/not-a-uuid/Similar", None, None),
                    ("item-similar-emby", "GET", "GET /emby/Items/{item_id}/Similar",
                     "/emby/Items/not-a-uuid/Similar", None, None),
                    ("item-collections", "GET", "GET /Items/{item_id}/Collections",
                     "/Items/not-a-uuid/Collections", None, None),
                    ("item-collections-emby", "GET", "GET /emby/Items/{item_id}/Collections",
                     "/emby/Items/not-a-uuid/Collections", None, None),
                    ("user-views", "GET", "GET /Users/{user_id}/Views",
                     "/Users/not-a-uuid/Views", None, None),
                    ("user-views-emby", "GET", "GET /emby/Users/{user_id}/Views",
                     "/emby/Users/not-a-uuid/Views", None, None),
                    ("user-items", "GET", "GET /Users/{user_id}/Items",
                     "/Users/not-a-uuid/Items", None, None),
                    ("user-items-emby", "GET", "GET /emby/Users/{user_id}/Items",
                     "/emby/Users/not-a-uuid/Items", None, None),
                    ("item-unknown-uuid-ancestors", "GET", "GET /Items/{item_id}/Ancestors",
                     "/Items/ffffffff-ffff-4fff-8fff-ffffffffffff/Ancestors", None, None),
                    ("item-unknown-uuid-ancestors-emby", "GET", "GET /emby/Items/{item_id}/Ancestors",
                     "/emby/Items/ffffffff-ffff-4fff-8fff-ffffffffffff/Ancestors", None, None),
                    ("user-unknown-uuid-items", "GET", "GET /Users/{user_id}/Items",
                     "/Users/ffffffff-ffff-4fff-8fff-ffffffffffff/Items", None, None),
                    ("user-unknown-uuid-items-emby", "GET", "GET /emby/Users/{user_id}/Items",
                     "/emby/Users/ffffffff-ffff-4fff-8fff-ffffffffffff/Items", None, None),
                    ("item-unknown-uuid-ancestors-trailing-slash", "GET", "GET /Items/{item_id}/Ancestors",
                     "/Items/ffffffff-ffff-4fff-8fff-ffffffffffff/Ancestors/", None, None),
                    ("item-unknown-uuid-ancestors-trailing-slash-emby", "GET", "GET /emby/Items/{item_id}/Ancestors",
                     "/emby/Items/ffffffff-ffff-4fff-8fff-ffffffffffff/Ancestors/", None, None),
                    ("user-unknown-uuid-items-trailing-slash", "GET", "GET /Users/{user_id}/Items",
                     "/Users/ffffffff-ffff-4fff-8fff-ffffffffffff/Items/", None, None),
                    ("user-unknown-uuid-items-trailing-slash-emby", "GET", "GET /emby/Users/{user_id}/Items",
                     "/emby/Users/ffffffff-ffff-4fff-8fff-ffffffffffff/Items/", None, None),
                    ("item-invalid-uuid-version-ancestors", "GET", "GET /Items/{item_id}/Ancestors",
                     "/Items/00000000-0000-0000-8000-000000000001/Ancestors", None, None),
                    ("item-invalid-uuid-version-ancestors-emby", "GET", "GET /emby/Items/{item_id}/Ancestors",
                     "/emby/Items/00000000-0000-0000-8000-000000000001/Ancestors", None, None),
                    ("item-invalid-uuid-variant-ancestors", "GET", "GET /Items/{item_id}/Ancestors",
                     "/Items/00000000-0000-4000-0000-000000000002/Ancestors", None, None),
                    ("item-invalid-uuid-variant-ancestors-emby", "GET", "GET /emby/Items/{item_id}/Ancestors",
                     "/emby/Items/00000000-0000-4000-0000-000000000002/Ancestors", None, None),
                    ("user-invalid-uuid-version-items", "GET", "GET /Users/{user_id}/Items",
                     "/Users/00000000-0000-0000-8000-000000000001/Items", None, None),
                    ("user-invalid-uuid-version-items-emby", "GET", "GET /emby/Users/{user_id}/Items",
                     "/emby/Users/00000000-0000-0000-8000-000000000001/Items", None, None),
                    ("user-invalid-uuid-variant-items", "GET", "GET /Users/{user_id}/Items",
                     "/Users/00000000-0000-4000-0000-000000000002/Items", None, None),
                    ("user-invalid-uuid-variant-items-emby", "GET", "GET /emby/Users/{user_id}/Items",
                     "/emby/Users/00000000-0000-4000-0000-000000000002/Items", None, None),
                    ("item-misplaced-uuid-separators-ancestors", "GET", "GET /Items/{item_id}/Ancestors",
                     "/Items/000000000-000-4000-8000-000000000099/Ancestors", None, None),
                    ("item-misplaced-uuid-separators-ancestors-emby", "GET", "GET /emby/Items/{item_id}/Ancestors",
                     "/emby/Items/000000000-000-4000-8000-000000000099/Ancestors", None, None),
                    ("user-misplaced-uuid-separators-items", "GET", "GET /Users/{user_id}/Items",
                     "/Users/000000000-000-4000-8000-000000000099/Items", None, None),
                    ("user-misplaced-uuid-separators-items-emby", "GET", "GET /emby/Users/{user_id}/Items",
                     "/emby/Users/000000000-000-4000-8000-000000000099/Items", None, None),
                    ("item-nonhex-uuid-ancestors", "GET", "GET /Items/{item_id}/Ancestors",
                     "/Items/g0000000-0000-4000-8000-000000000099/Ancestors", None, None),
                    ("item-nonhex-uuid-ancestors-emby", "GET", "GET /emby/Items/{item_id}/Ancestors",
                     "/emby/Items/g0000000-0000-4000-8000-000000000099/Ancestors", None, None),
                    ("user-nonhex-uuid-items", "GET", "GET /Users/{user_id}/Items",
                     "/Users/g0000000-0000-4000-8000-000000000099/Items", None, None),
                    ("user-nonhex-uuid-items-emby", "GET", "GET /emby/Users/{user_id}/Items",
                     "/emby/Users/g0000000-0000-4000-8000-000000000099/Items", None, None),
                    ("user-item-intros", "GET", "GET /Users/{user_id}/Items/{item_id}/Intros",
                     "/Users/not-a-uuid/Items/not-a-uuid/Intros", None, None),
                    ("user-item-intros-emby", "GET", "GET /emby/Users/{user_id}/Items/{item_id}/Intros",
                     "/emby/Users/not-a-uuid/Items/not-a-uuid/Intros", None, None),
                    ("image-index-out-of-range", "GET", "GET /Items/{item_id}/Images/{image_type}/{image_index}",
                     "/Items/00000000-0000-4000-8000-000000000001/Images/Primary/4", None, None),
                    ("image-index-out-of-range-emby", "GET", "GET /emby/Items/{item_id}/Images/{image_type}/{image_index}",
                     "/emby/Items/00000000-0000-4000-8000-000000000001/Images/Primary/4", None, None),
                    ("image-index-negative", "GET", "GET /Items/{item_id}/Images/{image_type}/{image_index}",
                     "/Items/00000000-0000-4000-8000-000000000001/Images/Primary/-1", None, None),
                    ("image-index-negative-emby", "GET", "GET /emby/Items/{item_id}/Images/{image_type}/{image_index}",
                     "/emby/Items/00000000-0000-4000-8000-000000000001/Images/Primary/-1", None, None),
                    ("playback-info-non-uuid-item", "POST", "POST /Items/{item_id}/PlaybackInfo",
                     "/Items/not-a-uuid/PlaybackInfo", None,
                     {"UserId": viewer.id, "DeviceProfile": {"DirectPlayProfiles": []}}),
                    ("playback-info-non-uuid-item-emby", "POST", "POST /emby/Items/{item_id}/PlaybackInfo",
                     "/emby/Items/not-a-uuid/PlaybackInfo", None,
                     {"UserId": viewer.id, "DeviceProfile": {"DirectPlayProfiles": []}}),
                    ("direct-stream-non-uuid-item", "GET", "GET /Videos/{item_id}/stream",
                     "/Videos/not-a-uuid/stream", None, None),
                    ("direct-stream-non-uuid-item-emby", "GET", "GET /emby/Videos/{item_id}/stream",
                     "/emby/Videos/not-a-uuid/stream", None, None),
                    ("hls-non-uuid-item", "GET", "GET /Videos/{item_id}/hls/{play_session_id}/{hls_session_id}/{asset_path}",
                     "/Videos/not-a-uuid/hls/00000000-0000-4000-8000-000000000002/" + "a" * 32 + "/master.m3u8", None, None),
                    ("hls-non-uuid-play-session", "GET", "GET /Videos/{item_id}/hls/{play_session_id}/{hls_session_id}/{asset_path}",
                     "/Videos/00000000-0000-4000-8000-000000000001/hls/not-a-uuid/" + "a" * 32 + "/master.m3u8", None, None),
                    ("hls-malformed-session-id", "GET", "GET /Videos/{item_id}/hls/{play_session_id}/{hls_session_id}/{asset_path}",
                     "/Videos/00000000-0000-4000-8000-000000000001/hls/00000000-0000-4000-8000-000000000002/not-a-session/master.m3u8", None, None),
                    ("hls-unlisted-asset", "GET", "GET /Videos/{item_id}/hls/{play_session_id}/{hls_session_id}/{asset_path}",
                     "/Videos/00000000-0000-4000-8000-000000000001/hls/00000000-0000-4000-8000-000000000002/" + "a" * 32 + "/private.bin", None, None),
                    ("hls-non-uuid-item-emby", "GET", "GET /emby/Videos/{item_id}/hls/{play_session_id}/{hls_session_id}/{asset_path}",
                     "/emby/Videos/not-a-uuid/hls/00000000-0000-4000-8000-000000000002/" + "a" * 32 + "/master.m3u8", None, None),
                    ("hls-non-uuid-play-session-emby", "GET", "GET /emby/Videos/{item_id}/hls/{play_session_id}/{hls_session_id}/{asset_path}",
                     "/emby/Videos/00000000-0000-4000-8000-000000000001/hls/not-a-uuid/" + "a" * 32 + "/master.m3u8", None, None),
                    ("hls-malformed-session-id-emby", "GET", "GET /emby/Videos/{item_id}/hls/{play_session_id}/{hls_session_id}/{asset_path}",
                     "/emby/Videos/00000000-0000-4000-8000-000000000001/hls/00000000-0000-4000-8000-000000000002/not-a-session/master.m3u8", None, None),
                    ("hls-unlisted-asset-emby", "GET", "GET /emby/Videos/{item_id}/hls/{play_session_id}/{hls_session_id}/{asset_path}",
                     "/emby/Videos/00000000-0000-4000-8000-000000000001/hls/00000000-0000-4000-8000-000000000002/" + "a" * 32 + "/private.bin", None, None),
                    ("item-encoded-separator", "GET", "GET /Items/{item_id}/Ancestors",
                     "/Items/not-a-uuid%2FAncestors", None, None),
                    ("item-encoded-separator-emby", "GET", "GET /emby/Items/{item_id}/Ancestors",
                     "/emby/Items/not-a-uuid%2FAncestors", None, None),
                    ("item-double-encoded-separator", "GET", "GET /Items/{item_id}/Ancestors",
                     "/Items/not-a-uuid%252FAncestors", None, None),
                    ("item-double-encoded-separator-emby", "GET", "GET /emby/Items/{item_id}/Ancestors",
                     "/emby/Items/not-a-uuid%252FAncestors", None, None),
                    ("hls-asset-encoded-separator", "GET", "GET /Videos/{item_id}/hls/{play_session_id}/{hls_session_id}/{asset_path}",
                     "/Videos/00000000-0000-4000-8000-000000000001/hls/00000000-0000-4000-8000-000000000002/" + "a" * 32 + "/master.m3u8%2Fprivate.bin", None, None),
                    ("hls-asset-encoded-separator-emby", "GET", "GET /emby/Videos/{item_id}/hls/{play_session_id}/{hls_session_id}/{asset_path}",
                     "/emby/Videos/00000000-0000-4000-8000-000000000001/hls/00000000-0000-4000-8000-000000000002/" + "a" * 32 + "/master.m3u8%2Fprivate.bin", None, None),
                )
                for index_in_matrix, (method, route_path, concrete_path) in enumerate(public_compat_routes):
                    request_body = (
                        {"Username": "fixture-viewer", "Pw": "fixture-password"}
                        if method == "POST" else None
                    )
                    response = client.request(
                        method, concrete_path,
                        headers={"Authorization": f"Bearer {alice}"},
                        json=request_body,
                    )
                    if response.status_code != 200:
                        raise RuntimeError(
                            f"public route changed behavior with a valid controller JWT: "
                            f"{method} {route_path}: {response.status_code}"
                        )
                    append_public_auth_case(
                        f"compat.public-controller-jwt-{index_in_matrix:02d}",
                        method, route_path,
                        {"headers": {"Authorization": "Bearer <controller-jwt>"},
                         **({"json": {"Username": "fixture-viewer", "Pw": "<redacted>"}}
                            if request_body else {})},
                        response, "controller-jwt-on-public-route",
                    )
                    if method == "POST":
                        compat.revoke(response.json().get("AccessToken", ""))
                    response = client.request(
                        method, concrete_path,
                        headers={"X-Emby-Token": "invalid-m0-token"},
                        json=request_body,
                    )
                    if response.status_code != 200:
                        raise RuntimeError(
                            f"public route required a valid MediaBrowser token: "
                            f"{method} {route_path}: {response.status_code}"
                        )
                    append_public_auth_case(
                        f"compat.public-invalid-mb-{index_in_matrix:02d}",
                        method, route_path,
                        {"headers": {"X-Emby-Token": "<invalid-media-browser-token>"},
                         **({"json": {"Username": "fixture-viewer", "Pw": "<redacted>"}}
                            if request_body else {})},
                        response, "invalid-media-browser-token-on-public-route",
                    )
                    if method == "POST":
                        compat.revoke(response.json().get("AccessToken", ""))
                for index_in_matrix, (method, route_path, concrete_path) in enumerate(protected_compat_routes):
                    response = client.request(
                        method, concrete_path,
                        headers={"Authorization": f"Bearer {alice}"},
                    )
                    if response.status_code != 401:
                        raise RuntimeError(
                            f"controller JWT unexpectedly reached protected Jellyfin route {method} {route_path}: "
                            f"{response.status_code}"
                        )
                    case_id = f"compat.protected-jwt-denied-{index_in_matrix:02d}"
                    append_compat_case(
                        case_id, f"{method} {route_path}",
                        {"headers": {"Authorization": "Bearer <controller-jwt>"},
                         "expected": "401 before the compatibility handler; no MediaBrowser credential"},
                        response, principal="controller-jwt",
                    )
                for index_in_matrix, (method, route_path, concrete_path) in enumerate(protected_compat_routes):
                    response = client.request(
                        method, concrete_path,
                        headers={
                            "Authorization": f"Bearer {alice}",
                            "X-Emby-Token": "invalid-media-browser-token",
                        },
                    )
                    if response.status_code != 401:
                        raise RuntimeError(
                            "invalid MediaBrowser X-Emby-Token fell through to controller JWT "
                            f"for {method} {route_path}: {response.status_code}"
                        )
                    append_compat_case(
                        f"compat.protected-jwt-invalid-x-emby-denied-{index_in_matrix:02d}",
                        f"{method} {route_path}",
                        {"headers": {
                            "Authorization": "Bearer <controller-jwt>",
                            "X-Emby-Token": "<invalid-media-browser-token>",
                        }, "expected": "401; invalid MediaBrowser token blocks controller JWT fallback"},
                        response, principal="controller-jwt-with-invalid-media-browser-token",
                    )
                for alias, route_path in (
                    ("canonical", "/Users/Me"),
                    ("emby", "/emby/Users/Me"),
                ):
                    response = client.get(
                        route_path,
                        headers={
                            "Authorization": f"Bearer {alice}",
                            "X-Emby-Token": token,
                        },
                    )
                    if (
                        response.status_code != 200
                        or response.json().get("Id") != viewer.id
                        or response.json().get("Name") != "Fixture Viewer"
                    ):
                        raise RuntimeError(
                            f"controller JWT changed the MediaBrowser principal at {route_path}"
                        )
                    append_compat_case(
                        f"compat.auth-context-controller-jwt-keeps-mb-principal-{alias}",
                        f"GET {route_path}",
                        {"headers": {
                            "Authorization": "Bearer <controller-jwt>",
                            "X-Emby-Token": "<media-browser-token>",
                        }, "expected": "Users/Me resolves only to the MediaBrowser viewer"},
                        response,
                        principal="media-browser-viewer-with-controller-jwt",
                    )
                for credential_name, invalid_headers, recorded_headers in (
                    ("x-emby", {"X-Emby-Token": "invalid-media-browser-token"},
                     {"X-Emby-Token": "<invalid-media-browser-token>"}),
                    ("authorization", {
                        "Authorization": jellyfin_authorization_header(
                            "invalid-media-browser-token",
                        ),
                    }, {
                        "Authorization": jellyfin_authorization_header(
                            "<invalid-media-browser-token>",
                        ),
                    }),
                ):
                    for index_in_matrix, (method, route_path, concrete_path) in enumerate(protected_compat_routes):
                        response = client.request(
                            method, concrete_path, headers=invalid_headers,
                        )
                        if response.status_code != 401:
                            raise RuntimeError(
                                f"invalid MediaBrowser {credential_name} token unexpectedly reached "
                                f"protected Jellyfin route {method} {route_path}: {response.status_code}"
                            )
                        append_compat_case(
                            f"compat.protected-invalid-token-{credential_name}-denied-"
                            f"{index_in_matrix:02d}",
                            f"{method} {route_path}",
                            {"headers": recorded_headers,
                             "expected": "401 for invalid MediaBrowser token"},
                            response, principal="invalid-media-browser-token",
                        )
                if len(protected_compat_routes) != 74:
                    raise RuntimeError(
                        "Expected 74 MediaBrowser-protected compatibility operations in the current route inventory; "
                        f"found {len(protected_compat_routes)}."
                    )
                # Probe invalid dynamic path values against every protected
                # route template that accepts them. The hand-curated cases
                # below preserve important historical vectors; this generated
                # cross-product prevents a newly added alias or handler from
                # silently escaping the dynamic-path fallback review.
                dynamic_value_vectors = {
                    "item_id": (
                        ("non-uuid", "not-a-uuid"),
                        ("invalid-version", "00000000-0000-0000-8000-000000000001"),
                        ("invalid-variant", "00000000-0000-4000-0000-000000000002"),
                        ("misplaced-separators", "000000000-000-4000-8000-000000000099"),
                        ("nonhex", "g0000000-0000-4000-8000-000000000099"),
                        ("unknown-uuid", "ffffffff-ffff-4fff-8fff-ffffffffffff"),
                    ),
                    "user_id": (
                        ("non-uuid", "not-a-uuid"),
                        ("invalid-version", "00000000-0000-0000-8000-000000000001"),
                        ("invalid-variant", "00000000-0000-4000-0000-000000000002"),
                        ("misplaced-separators", "000000000-000-4000-8000-000000000099"),
                        ("nonhex", "g0000000-0000-4000-8000-000000000099"),
                        ("unknown-uuid", "ffffffff-ffff-4fff-8fff-ffffffffffff"),
                    ),
                    "play_session_id": (
                        ("malformed", "not-a-uuid"),
                        ("unknown-uuid", "ffffffff-ffff-4fff-8fff-ffffffffffff"),
                    ),
                    "hls_session_id": (
                        ("malformed", "not-a-session"),
                        ("short-hex", "deadbeef"),
                    ),
                    "asset_path": (("unlisted-asset", "unlisted.txt"),),
                    "image_type": (("unlisted-type", "Unlisted"),),
                    "image_index": (
                        ("negative-index", "-1"),
                        ("out-of-range-index", "999999"),
                    ),
                    "preference_id": (("unsupported-preference", "unsupported"),),
                }
                for route_index, (method, route_path, _concrete_path) in enumerate(
                    protected_compat_routes
                ):
                    path_parameters = re.findall(
                        r"\{([^}:]+)(?::[^}]+)?\}", route_path,
                    )
                    for parameter in path_parameters:
                        for value_class, invalid_value in dynamic_value_vectors.get(
                            parameter, ()
                        ):
                            concrete_path = re.sub(
                                r"\{([^}:]+)(?::[^}]+)?\}",
                                lambda match: (
                                    invalid_value
                                    if match.group(1) == parameter
                                    else representative_values[match.group(1)]
                                ),
                                route_path,
                            )
                            request_body = (
                                {"UserId": viewer.id,
                                 "DeviceProfile": {"DirectPlayProfiles": []}}
                                if method == "POST" and route_path.endswith("/PlaybackInfo")
                                else None
                            )
                            dynamic_path_fallback_cases += ((
                                f"route-{route_index:02d}-{parameter}-{value_class}",
                                method,
                                f"{method} {route_path}",
                                concrete_path,
                                None,
                                request_body,
                            ),)
                for index_in_matrix, (method, route_path, concrete_path) in enumerate(protected_compat_routes):
                    response = client.request(
                        method, concrete_path,
                        headers={"X-Emby-Token": "invalid-m0-token"},
                    )
                    if response.status_code != 401:
                        raise RuntimeError(
                            f"invalid MediaBrowser token unexpectedly reached {method} {route_path}: "
                            f"{response.status_code}"
                        )
                    append_compat_case(
                        f"compat.invalid-mb-denied-{index_in_matrix:02d}",
                        f"{method} {route_path}",
                        {"headers": {"X-Emby-Token": "<invalid-media-browser-token>"},
                         "expected": "401 before the compatibility handler"},
                        response, principal="invalid-media-browser-token",
                    )
                media_browser_get_routes = [
                    row for row in protected_compat_routes if row[0] == "GET"
                ]
                if len(media_browser_get_routes) != 62:
                    raise RuntimeError(
                        "Expected 62 protected Jellyfin GET operations in the current route inventory; "
                        f"found {len(media_browser_get_routes)}."
                    )
                for index_in_matrix, (method, route_path, concrete_path) in enumerate(media_browser_get_routes):
                    response = client.get(
                        concrete_path, headers={"X-Emby-Token": token},
                    )
                    hls_asset_route = "/hls/" in route_path.casefold()
                    if hls_asset_route and response.status_code != 401:
                        raise RuntimeError(
                            f"HLS asset unexpectedly accepted a MediaBrowser token without a scoped ticket: "
                            f"{method} {route_path} returned {response.status_code}"
                        )
                    if not hls_asset_route and response.status_code == 401:
                        raise RuntimeError(
                            f"valid MediaBrowser token was rejected for {method} {route_path}"
                        )
                    expected = (
                        "scoped playback ticket required; MediaBrowser token alone is denied"
                        if hls_asset_route else
                        "valid token reaches the route; response is route-specific"
                    )
                    append_compat_case(
                        f"compat.valid-mb-get-{index_in_matrix:02d}",
                        f"{method} {route_path}",
                        {"headers": {"X-Emby-Token": "<media-browser-token>"},
                         "expected": expected},
                        response, principal="media-browser-viewer",
                    )
                for index_in_matrix, (method, route_path, concrete_path) in enumerate(media_browser_get_routes):
                    baseline = client.get(
                        concrete_path, headers={"X-Emby-Token": token},
                    )
                    response = client.get(
                        concrete_path,
                        headers={
                            "X-Emby-Token": token,
                            "Authorization": f"Bearer {alice}",
                        },
                    )
                    if (
                        response.status_code != baseline.status_code
                        or response.content != baseline.content
                    ):
                        raise RuntimeError(
                            "controller JWT changed the valid MediaBrowser response for "
                            f"{method} {route_path}: {baseline.status_code} -> "
                            f"{response.status_code}"
                        )
                    hls_asset_route = "/hls/" in route_path.casefold()
                    expected = (
                        "scoped playback ticket required; valid X-Emby-Token takes precedence over controller JWT"
                        if hls_asset_route else
                        "response matches valid X-Emby-Token baseline; MediaBrowser principal takes precedence over controller JWT"
                    )
                    append_compat_case(
                        f"compat.valid-mb-x-emby-with-controller-jwt-{index_in_matrix:02d}",
                        f"{method} {route_path}",
                        {"headers": {
                            "X-Emby-Token": "<media-browser-token>",
                            "Authorization": "Bearer <controller-jwt>",
                        }, "expected": expected},
                        response,
                        principal="media-browser-viewer-with-controller-jwt",
                    )
                authorization_value = jellyfin_authorization_header(token)
                for index_in_matrix, (method, route_path, concrete_path) in enumerate(media_browser_get_routes):
                    response = client.get(
                        concrete_path, headers={"Authorization": authorization_value},
                    )
                    hls_asset_route = "/hls/" in route_path.casefold()
                    if hls_asset_route and response.status_code != 401:
                        raise RuntimeError(
                            f"HLS asset unexpectedly accepted a MediaBrowser Authorization header without a scoped ticket: "
                            f"{method} {route_path} returned {response.status_code}"
                        )
                    if not hls_asset_route and response.status_code == 401:
                        raise RuntimeError(
                            f"valid MediaBrowser Authorization header was rejected for {method} {route_path}"
                        )
                    expected = (
                        "scoped playback ticket required; MediaBrowser Authorization alone is denied"
                        if hls_asset_route else
                        "valid MediaBrowser Authorization reaches the route; response is route-specific"
                    )
                    append_compat_case(
                        f"compat.valid-mb-authorization-get-{index_in_matrix:02d}",
                        f"{method} {route_path}",
                        {"headers": {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""},
                         "expected": expected},
                        response, principal="media-browser-viewer",
                    )
                protected_compat_write_routes = sorted(
                    (row for row in protected_compat_routes if row[0] not in {"GET", "HEAD", "OPTIONS"}),
                    key=lambda row: (row[2].rstrip("/").endswith("/Logout"), row),
                )
                if len(protected_compat_write_routes) != 12:
                    raise RuntimeError(
                        "Expected 12 protected Jellyfin non-GET operations in the current route inventory; "
                        f"found {len(protected_compat_write_routes)}."
                    )
                protected_write_baselines = {}
                for index_in_matrix, (method, route_path, concrete_path) in enumerate(protected_compat_write_routes):
                    write_login = client.post(
                        "/Users/AuthenticateByName",
                        json={"Username": "fixture-viewer", "Pw": "fixture-password"},
                    )
                    if write_login.status_code != 200:
                        raise RuntimeError("could not issue synthetic token for X-Emby write-route auth matrix")
                    response = client.request(
                        method, concrete_path,
                        headers={"X-Emby-Token": write_login.json()["AccessToken"]},
                    )
                    if response.status_code == 401:
                        raise RuntimeError(
                            f"valid X-Emby-Token was rejected for {method} {route_path}"
                        )
                    protected_write_baselines[f"{method} {route_path}"] = response
                    append_compat_case(
                        f"compat.valid-mb-write-emby-{index_in_matrix:02d}",
                        f"{method} {route_path}",
                        {"headers": {"X-Emby-Token": "<media-browser-token>"},
                         "expected": "valid X-Emby-Token baseline; empty request may fail route validation"},
                        response, principal="media-browser-viewer",
                    )
                for index_in_matrix, (method, route_path, concrete_path) in enumerate(protected_compat_write_routes):
                    write_login = client.post(
                        "/Users/AuthenticateByName",
                        json={"Username": "fixture-viewer", "Pw": "fixture-password"},
                    )
                    if write_login.status_code != 200:
                        raise RuntimeError("could not issue synthetic token for Authorization write-route auth matrix")
                    authorization_value = jellyfin_authorization_header(write_login.json()["AccessToken"])
                    response = client.request(
                        method, concrete_path, headers={"Authorization": authorization_value},
                    )
                    baseline = protected_write_baselines[f"{method} {route_path}"]
                    if response.status_code != baseline.status_code or response.content != baseline.content:
                        raise RuntimeError(
                            f"MediaBrowser Authorization changed the valid-token write response for "
                            f"{method} {route_path}: {baseline.status_code} -> {response.status_code}"
                        )
                    append_compat_case(
                        f"compat.valid-mb-write-authorization-{index_in_matrix:02d}",
                        f"{method} {route_path}",
                        {"headers": {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""},
                         "expected": "response matches valid X-Emby-Token baseline byte-for-byte"},
                        response, principal="media-browser-viewer",
                    )
                for index_in_matrix, (method, route_path, concrete_path) in enumerate(protected_compat_write_routes):
                    write_login = client.post(
                        "/Users/AuthenticateByName",
                        json={"Username": "fixture-viewer", "Pw": "fixture-password"},
                    )
                    if write_login.status_code != 200:
                        raise RuntimeError("could not issue synthetic token for controller-JWT write precedence matrix")
                    response = client.request(
                        method, concrete_path,
                        headers={
                            "X-Emby-Token": write_login.json()["AccessToken"],
                            "Authorization": f"Bearer {alice}",
                        },
                    )
                    baseline = protected_write_baselines[f"{method} {route_path}"]
                    if response.status_code != baseline.status_code or response.content != baseline.content:
                        raise RuntimeError(
                            f"controller JWT changed the valid MediaBrowser write response for "
                            f"{method} {route_path}: {baseline.status_code} -> {response.status_code}"
                        )
                    append_compat_case(
                        f"compat.valid-mb-write-with-controller-jwt-{index_in_matrix:02d}",
                        f"{method} {route_path}",
                        {"headers": {
                            "X-Emby-Token": "<media-browser-token>",
                            "Authorization": "Bearer <controller-jwt>",
                        }, "expected": "response matches valid-token-only baseline byte-for-byte alongside controller JWT"},
                        response,
                        principal="media-browser-viewer-with-controller-jwt",
                    )
                login_body = {"Username": "fixture-viewer", "Pw": "<redacted>"}
                login_response = {key: value for key, value in login.json().items() if key != "AccessToken"}
                cases.append({
                    "id": "compat.login", "route": "POST /Users/AuthenticateByName", "principal": "anonymous",
                    "request": {"json": login_body},
                    "response": {"status": login.status_code, "json": _scrub(login_response)},
                })
                controller_jwt = client.get(
                    "/System/Info", headers={"Authorization": f"Bearer {alice}"},
                )
                append_compat_case(
                    "compat.system-info-controller-jwt-denied", "GET /System/Info",
                    {"headers": {"Authorization": "Bearer <controller-jwt>"},
                     "expected": "controller JWT does not authenticate a protected Jellyfin route"},
                    controller_jwt, principal="controller-jwt",
                )
                wireguard_state = AppState(
                    node_token_store_path=tmp / "wireguard-node_tokens.json",
                )
                wireguard_app = build_app(
                    wireguard_state,
                    ScenarioManager(tmp / "wireguard-scenarios.json", wireguard_state),
                    auth_config=AuthConfig(enabled=True), user_manager=users,
                    jellyfin_compat_runtime=JellyfinCompatibilityRuntime(
                        user_manager=users, database_path=compat.database_path,
                    ),
                )
                wireguard_app.state.media_catalog_runtime = (
                    index, LocalAdapter(), "viewer:alice", viewer.id,
                )
                isolated_values = {
                    key: value for key, value in os.environ.items()
                    if key.startswith(ISOLATED_ENV_PREFIXES)
                }
                for key in isolated_values:
                    os.environ.pop(key, None)
                try:
                    wireguard_protected_responses = []
                    wireguard_fallthroughs = []
                    with TestClient(
                        wireguard_app, raise_server_exceptions=False,
                        client=("10.200.1.2", 45000),
                    ) as wireguard_client:
                        wireguard = wireguard_client.get("/System/Info")
                        for index_in_matrix, (method, route_path, concrete_path) in enumerate(public_compat_routes):
                            request_body = (
                                {"Username": "fixture-viewer", "Pw": "fixture-password"}
                                if method == "POST" else None
                            )
                            response = wireguard_client.request(
                                method, concrete_path, json=request_body,
                            )
                            if response.status_code != 200:
                                raise RuntimeError(
                                    f"public route changed behavior for trusted WireGuard source: "
                                    f"{method} {route_path}: {response.status_code}"
                                )
                            append_public_auth_case(
                                f"compat.public-wireguard-{index_in_matrix:02d}",
                                method, route_path,
                                {"source": "10.200.1.2",
                                 **({"json": {"Username": "fixture-viewer", "Pw": "<redacted>"}}
                                    if request_body else {})},
                                response, "wireguard-source-on-public-route",
                            )
                            if method == "POST":
                                compat.revoke(response.json().get("AccessToken", ""))
                        for index_in_matrix, (method, route_path, concrete_path) in enumerate(protected_compat_routes):
                            response = wireguard_client.request(method, concrete_path)
                            if response.status_code != 401:
                                raise RuntimeError(
                                    f"trusted WireGuard source unexpectedly reached protected Jellyfin route "
                                    f"{method} {route_path}: {response.status_code}"
                                )
                            wireguard_protected_responses.append((
                                f"compat.protected-wireguard-denied-{index_in_matrix:02d}",
                                f"{method} {route_path}", concrete_path, response,
                            ))
                        for credential_name, invalid_headers, recorded_headers in (
                            ("x-emby", {"X-Emby-Token": "invalid-media-browser-token"},
                             {"X-Emby-Token": "<invalid-media-browser-token>"}),
                            ("authorization", {
                                "Authorization": jellyfin_authorization_header(
                                    "invalid-media-browser-token",
                                ),
                            }, {
                                "Authorization": jellyfin_authorization_header(
                                    "<invalid-media-browser-token>",
                                ),
                            }),
                        ):
                            for index_in_matrix, (method, route_path, concrete_path) in enumerate(
                                protected_compat_routes,
                            ):
                                response = wireguard_client.request(
                                    method, concrete_path, headers=invalid_headers,
                                )
                                if response.status_code != 401:
                                    raise RuntimeError(
                                        f"invalid MediaBrowser {credential_name} token fell through to "
                                        f"trusted WireGuard for {method} {route_path}: {response.status_code}"
                                    )
                                append_compat_case(
                                    f"compat.protected-wireguard-invalid-{credential_name}-denied-"
                                    f"{index_in_matrix:02d}",
                                    f"{method} {route_path}",
                                    {"source": "10.200.1.2", "headers": recorded_headers,
                                     "expected": "401; invalid MediaBrowser token blocks WireGuard fallback"},
                                    response,
                                    principal=f"wireguard-source-with-invalid-{credential_name}-token",
                                )
                        for index_in_matrix, (method, route_path, concrete_path) in enumerate(
                            protected_compat_write_routes,
                        ):
                            write_login = client.post(
                                "/Users/AuthenticateByName",
                                json={"Username": "fixture-viewer", "Pw": "fixture-password"},
                            )
                            if write_login.status_code != 200:
                                raise RuntimeError("could not issue synthetic token for WireGuard write precedence matrix")
                            response = wireguard_client.request(
                                method, concrete_path,
                                headers={"X-Emby-Token": write_login.json()["AccessToken"]},
                            )
                            baseline = protected_write_baselines[f"{method} {route_path}"]
                            if response.status_code != baseline.status_code or response.content != baseline.content:
                                raise RuntimeError(
                                    f"trusted WireGuard changed the valid MediaBrowser write response for "
                                    f"{method} {route_path}: {baseline.status_code} -> {response.status_code}"
                                )
                            append_compat_case(
                                f"compat.valid-mb-write-with-wireguard-{index_in_matrix:02d}",
                                f"{method} {route_path}",
                                {"source": "10.200.1.2",
                                 "headers": {"X-Emby-Token": "<media-browser-token>"},
                                 "expected": "response matches valid-token-only baseline byte-for-byte from a trusted WireGuard source"},
                                response,
                                principal="media-browser-viewer-with-wireguard-source",
                            )
                        for alias, route_path in (
                            ("canonical", "/Users/Me"),
                            ("emby", "/emby/Users/Me"),
                        ):
                            response = wireguard_client.get(
                                route_path, headers={"X-Emby-Token": token},
                            )
                            if (
                                response.status_code != 200
                                or response.json().get("Id") != viewer.id
                                or response.json().get("Name") != "Fixture Viewer"
                            ):
                                raise RuntimeError(
                                    f"trusted WireGuard changed the MediaBrowser principal at {route_path}"
                                )
                            append_compat_case(
                                f"compat.auth-context-wireguard-keeps-mb-principal-{alias}",
                                f"GET {route_path}",
                                {"source": "10.200.1.2",
                                 "headers": {"X-Emby-Token": "<media-browser-token>"},
                                 "expected": "Users/Me resolves only to the MediaBrowser viewer"},
                                response,
                                principal="media-browser-viewer-with-wireguard-source",
                            )
                        for index_in_matrix, (method, route_path, concrete_path) in enumerate(media_browser_get_routes):
                            baseline = client.get(
                                concrete_path, headers={"X-Emby-Token": token},
                            )
                            response = wireguard_client.get(
                                concrete_path, headers={"X-Emby-Token": token},
                            )
                            if (
                                response.status_code != baseline.status_code
                                or response.content != baseline.content
                            ):
                                raise RuntimeError(
                                    "trusted WireGuard source changed the valid MediaBrowser response for "
                                    f"{method} {route_path}: {baseline.status_code} -> "
                                    f"{response.status_code}"
                                )
                            hls_asset_route = "/hls/" in route_path.casefold()
                            expected = (
                                "scoped playback ticket required; valid X-Emby-Token takes precedence over trusted WireGuard source"
                                if hls_asset_route else
                                "response matches valid X-Emby-Token baseline; MediaBrowser principal takes precedence over trusted WireGuard source"
                            )
                            append_compat_case(
                                f"compat.valid-mb-x-emby-with-wireguard-{index_in_matrix:02d}",
                                f"{method} {route_path}",
                                {"source": "10.200.1.2", "headers": {
                                    "X-Emby-Token": "<media-browser-token>",
                                }, "expected": expected},
                                response,
                                principal="media-browser-viewer-with-wireguard-source",
                            )
                        for suffix, route, path, params in (
                            ("non-uuid-item", "GET /Items/{item_id}", "/Items/not-a-uuid", None),
                            ("non-uuid-item-emby", "GET /emby/Items/{item_id}", "/emby/Items/not-a-uuid", None),
                            ("non-uuid-user", "GET /Users/{user_id}", "/Users/not-a-uuid", None),
                            ("non-uuid-user-emby", "GET /emby/Users/{user_id}", "/emby/Users/not-a-uuid", None),
                            ("unsupported-preference", "GET /DisplayPreferences/{preference_id}",
                             "/DisplayPreferences/unsupported",
                             {"userId": viewer.id, "client": "emby"}),
                            ("unsupported-preference-emby", "GET /emby/DisplayPreferences/{preference_id}",
                             "/emby/DisplayPreferences/unsupported",
                             {"userId": viewer.id, "client": "emby"}),
                            ("unlisted-artwork", "GET /Items/{item_id}/Images/{image_type}",
                             "/Items/00000000-0000-4000-8000-000000000001/Images/Unlisted", None),
                            ("unlisted-artwork-emby", "GET /emby/Items/{item_id}/Images/{image_type}",
                             "/emby/Items/00000000-0000-4000-8000-000000000001/Images/Unlisted", None),
                            ("non-uuid-nested-user-item-user", "GET /Users/{user_id}/Items/{item_id}",
                             "/Users/not-a-uuid/Items/00000000-0000-4000-8000-000000000001", None),
                            ("non-uuid-nested-user-item-user-emby", "GET /emby/Users/{user_id}/Items/{item_id}",
                             "/emby/Users/not-a-uuid/Items/00000000-0000-4000-8000-000000000001", None),
                            ("non-uuid-nested-user-item-item", "GET /Users/{user_id}/Items/{item_id}",
                             f"/Users/{viewer.id}/Items/not-a-uuid", None),
                            ("non-uuid-nested-user-item-item-emby", "GET /emby/Users/{user_id}/Items/{item_id}",
                             f"/emby/Users/{viewer.id}/Items/not-a-uuid", None),
                            ("non-uuid-nested-user-data-item", "GET /Users/{user_id}/Items/{item_id}/UserData",
                             f"/Users/{viewer.id}/Items/not-a-uuid/UserData", None),
                            ("non-uuid-nested-user-data-item-emby", "GET /emby/Users/{user_id}/Items/{item_id}/UserData",
                             f"/emby/Users/{viewer.id}/Items/not-a-uuid/UserData", None),
                            ("non-uuid-useritems-item", "GET /UserItems/{item_id}/UserData",
                             "/UserItems/not-a-uuid/UserData", {"userId": viewer.id}),
                            ("non-uuid-useritems-item-emby", "GET /emby/UserItems/{item_id}/UserData",
                             "/emby/UserItems/not-a-uuid/UserData", {"userId": viewer.id}),
                        ):
                            wireguard_fallthroughs.append((
                                suffix, route, path, params, wireguard_client.get(path, params=params), None,
                            ))
                        for case_id, method, route, path, params, request_body in dynamic_path_fallback_cases:
                            response = wireguard_client.request(
                                method, path, params=params, json=request_body,
                            )
                            wireguard_fallthroughs.append((
                                f"dynamic-{case_id}", route, path, params, response, request_body,
                            ))
                finally:
                    os.environ.update(isolated_values)
                for case_id, route, concrete_path, response in wireguard_protected_responses:
                    append_compat_case(
                        case_id, route,
                        {"source": "10.200.1.2",
                         "expected": "401 before the compatibility handler; no MediaBrowser credential"},
                        response, principal="wireguard-source",
                    )
                append_compat_case(
                    "compat.system-info-wireguard-denied", "GET /System/Info",
                    {"source": "10.200.1.2", "expected": "WireGuard bypass does not authenticate a protected Jellyfin route"},
                    wireguard, principal="wireguard-source",
                )
                for suffix, route, _path, params, response, request_body in wireguard_fallthroughs:
                    response_type = response.headers.get("content-type", "").casefold()
                    if response.status_code not in {401, 403, 404} or response_type.startswith(
                        ("video/", "audio/", "image/")
                    ):
                        raise RuntimeError(
                            f"trusted WireGuard shape fallthrough returned a useful representation: "
                            f"{route} status={response.status_code} type={response_type}"
                        )
                    append_compat_case(
                        f"compat.wireguard-fallthrough-{suffix}", route,
                        {"source": "10.200.1.2", "query": {
                            key: ("<viewer-id>" if key == "userId" else value)
                            for key, value in (params or {}).items()
                        } or None,
                         **({"json": {key: ("<viewer-id>" if key.casefold() == "userid" else value)
                                      for key, value in request_body.items()}} if request_body else {}),
                         "expected": "WireGuard-authenticated compatibility fallthrough exposes no useful result"},
                        response, principal="wireguard-source-fallback",
                    )
                for case_id, route, path in (
                    ("compat.login-lowercase", "POST /Users/authenticatebyname", "/Users/authenticatebyname"),
                    ("compat.login-emby", "POST /emby/Users/AuthenticateByName", "/emby/Users/AuthenticateByName"),
                ):
                    alias_login = client.post(path, json={"Username": "fixture-viewer", "Pw": "fixture-password"})
                    alias_document = {key: value for key, value in alias_login.json().items() if key != "AccessToken"}
                    cases.append({
                        "id": case_id, "route": route, "principal": "anonymous",
                        "request": {"json": login_body},
                        "response": {"status": alias_login.status_code, "json": _scrub(alias_document)},
                    })
                    compat.revoke(alias_login.json().get("AccessToken", ""))
                login_error_cases = (
                    ("unknown-user", {"Username": "m0-unknown-user", "Pw": "m0-invalid-password"},
                     {"Username": "<unknown-user>", "Pw": "<redacted>"}, 401),
                    ("wrong-password", {"Username": "fixture-viewer", "Pw": "m0-invalid-password"},
                     {"Username": "<viewer>", "Pw": "<redacted>"}, 401),
                    ("empty-username", {"Username": "", "Pw": "m0-invalid-password"},
                     {"Username": "", "Pw": "<redacted>"}, 422),
                    ("empty-password", {"Username": "fixture-viewer", "Pw": ""},
                     {"Username": "<viewer>", "Pw": ""}, 422),
                    ("missing-username", {"Pw": "m0-invalid-password"},
                     {"Pw": "<redacted>"}, 422),
                    ("missing-password", {"Username": "fixture-viewer"},
                     {"Username": "<viewer>"}, 422),
                    ("username-wrong-type", {"Username": ["fixture-viewer"], "Pw": "m0-invalid-password"},
                     {"Username": ["<viewer>"], "Pw": "<redacted>"}, 422),
                    ("password-wrong-type", {"Username": "fixture-viewer", "Pw": ["m0-invalid-password"]},
                     {"Username": "<viewer>", "Pw": "<redacted>"}, 422),
                    ("unexpected-field", {"Username": "fixture-viewer", "Pw": "m0-invalid-password",
                                           "Unexpected": "ignored"},
                     {"Username": "<viewer>", "Pw": "<redacted>", "Unexpected": "<omitted>"}, 422),
                )
                login_routes = (
                    ("canonical", "POST /Users/AuthenticateByName", "/Users/AuthenticateByName"),
                    ("canonical-lowercase", "POST /Users/authenticatebyname", "/Users/authenticatebyname"),
                    ("emby", "POST /emby/Users/AuthenticateByName", "/emby/Users/AuthenticateByName"),
                    ("emby-lowercase", "POST /emby/Users/authenticatebyname", "/emby/Users/authenticatebyname"),
                )
                for alias, route, path in login_routes:
                    for shape, body, sanitized_body, expected_status in login_error_cases:
                        login_response = client.post(path, json=body)
                        if login_response.status_code != expected_status:
                            raise RuntimeError(
                                f"login {shape} on {alias} returned HTTP "
                                f"{login_response.status_code}, expected {expected_status}"
                            )
                        cases.append({
                            "id": f"compat.login-{shape}-{alias}",
                            "route": route, "principal": "anonymous",
                            "request": {"json": sanitized_body},
                            # Pydantic validation errors echo submitted values;
                            # retain only status so no password or username leaks.
                            "response": {"status": login_response.status_code},
                        })
                views = client.get(f"/Users/{viewer.id}/Views", headers=emby_headers)
                if views.status_code != 200:
                    raise RuntimeError(f"synthetic Jellyfin-compatible view query failed: {views.status_code} {views.text[:200]}")
                movie_view = next(row for row in views.json()["Items"] if row.get("CollectionType") == "movies")
                user_listing = client.get(
                    f"/Users/{viewer.id}/Items",
                    params={"ParentId": movie_view["Id"], "Limit": 10}, headers=emby_headers,
                ).json()
                movie = user_listing["Items"][0]
                movie_id = movie["Id"]
                hls_movie_id = next(
                    row["Id"] for row in user_listing["Items"]
                    if row.get("Name") == "HLS Fixture"
                )
                other_viewer = users.create_user(
                    "fixture-other-viewer", "Other Fixture Viewer", password="other-password",
                )
                other_login = client.post(
                    "/Users/AuthenticateByName",
                    json={"Username": "fixture-other-viewer", "Pw": "other-password"},
                )
                if other_login.status_code != 200:
                    raise RuntimeError("could not issue second MediaBrowser identity for credential precedence matrix")
                other_authorization = jellyfin_authorization_header(
                    other_login.json()["AccessToken"],
                )
                for index_in_matrix, (method, route_path, concrete_path) in enumerate(media_browser_get_routes):
                    baseline = client.get(
                        concrete_path, headers={"X-Emby-Token": token},
                    )
                    response = client.get(
                        concrete_path,
                        headers={
                            "X-Emby-Token": token,
                            "Authorization": other_authorization,
                        },
                    )
                    if (
                        response.status_code != baseline.status_code
                        or response.content != baseline.content
                    ):
                        raise RuntimeError(
                            "later valid MediaBrowser Authorization changed the first-present "
                            f"X-Emby-Token response for {method} {route_path}: "
                            f"{baseline.status_code} -> {response.status_code}"
                        )
                    hls_asset_route = "/hls/" in route_path.casefold()
                    expected = (
                        "scoped playback ticket required; later MediaBrowser Authorization is not a ticket"
                        if hls_asset_route else
                        "response matches valid X-Emby-Token baseline; first-present credential keeps the Alice principal"
                    )
                    append_compat_case(
                        f"compat.valid-mb-x-emby-before-other-authorization-{index_in_matrix:02d}",
                        f"{method} {route_path}",
                        {"headers": {
                            "X-Emby-Token": "<alice-media-browser-token>",
                            "Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<other-viewer-media-browser-token>\"",
                        }, "expected": expected},
                        response,
                        principal="alice-media-browser-token-before-other-viewer-authorization",
                    )
                cross_principal_routes = [
                    row for row in protected_compat_routes
                    if row[0] == "GET" and "{user_id}" in row[1]
                ]
                if len(cross_principal_routes) != 12:
                    raise RuntimeError(
                        "Expected 12 protected user-path GET aliases for cross-principal checks; "
                        f"found {len(cross_principal_routes)}."
                    )
                for credential_name, credential_header, recorded_header in (
                    ("x-emby", {"X-Emby-Token": token},
                     {"X-Emby-Token": "<media-browser-token>"}),
                    ("authorization", {"Authorization": jellyfin_authorization_header(token)},
                     {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                ):
                    for index_in_matrix, (method, route_path, _concrete_path) in enumerate(cross_principal_routes):
                        other_path = re.sub(
                            r"\{([^}:]+)(?::[^}]+)?\}",
                            lambda match: ({**representative_values, "user_id": other_viewer.id})[match.group(1)],
                            route_path,
                        )
                        response = client.get(other_path, headers=credential_header)
                        if response.status_code not in {403, 404}:
                            raise RuntimeError(
                                f"cross-principal Jellyfin path exposed a response: "
                                f"{method} {route_path} returned {response.status_code}"
                            )
                        append_compat_case(
                            f"compat.cross-principal-user-path-{credential_name}-{index_in_matrix:02d}",
                            f"{method} {route_path}",
                            {"path_user_id": "{other_user_id}", "headers": recorded_header,
                             "expected": "valid token for another viewer receives no media data"},
                            response, principal="media-browser-viewer-cross-principal",
                        )
                cross_principal_query_routes = [
                    ("GET", "/DisplayPreferences/{preference_id}", "/DisplayPreferences/usersettings",
                     {"userId": other_viewer.id, "client": "emby"}),
                    ("GET", "/emby/DisplayPreferences/{preference_id}", "/emby/DisplayPreferences/usersettings",
                     {"userId": other_viewer.id, "client": "emby"}),
                    ("GET", "/Items/Latest", "/Items/Latest", {"userId": other_viewer.id}),
                    ("GET", "/emby/Items/Latest", "/emby/Items/Latest", {"userId": other_viewer.id}),
                    ("GET", "/Items/Filters", "/Items/Filters", {"userId": other_viewer.id}),
                    ("GET", "/Items/Filters2", "/Items/Filters2", {"userId": other_viewer.id}),
                    ("GET", "/emby/Items/Filters", "/emby/Items/Filters", {"userId": other_viewer.id}),
                    ("GET", "/emby/Items/Filters2", "/emby/Items/Filters2", {"userId": other_viewer.id}),
                    ("GET", "/UserItems/Resume", "/UserItems/Resume", {"userId": other_viewer.id}),
                    ("GET", "/emby/UserItems/Resume", "/emby/UserItems/Resume", {"userId": other_viewer.id}),
                    ("GET", "/Shows/NextUp", "/Shows/NextUp", {"userId": other_viewer.id}),
                    ("GET", "/emby/Shows/NextUp", "/emby/Shows/NextUp", {"userId": other_viewer.id}),
                    ("GET", "/Items/{item_id}", f"/Items/{movie_id}", {"UserId": other_viewer.id}),
                    ("GET", "/emby/Items/{item_id}", f"/emby/Items/{movie_id}", {"UserId": other_viewer.id}),
                ]
                for family in ("Ancestors", "ThemeMedia", "Similar", "Collections"):
                    cross_principal_query_routes.extend((
                        ("GET", f"/Items/{{item_id}}/{family}", f"/Items/{movie_id}/{family}",
                         {"userId": other_viewer.id}),
                        ("GET", f"/emby/Items/{{item_id}}/{family}", f"/emby/Items/{movie_id}/{family}",
                         {"userId": other_viewer.id}),
                    ))
                if len(cross_principal_query_routes) != 22:
                    raise RuntimeError(
                        "Expected 22 protected user-query GET aliases for cross-principal checks; "
                        f"found {len(cross_principal_query_routes)}."
                    )
                for credential_name, credential_header, recorded_header in (
                    ("x-emby", {"X-Emby-Token": token},
                     {"X-Emby-Token": "<media-browser-token>"}),
                    ("authorization", {"Authorization": jellyfin_authorization_header(token)},
                     {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                ):
                    for index_in_matrix, (method, route_path, concrete_path, params) in enumerate(cross_principal_query_routes):
                        response = client.request(method, concrete_path, params=params, headers=credential_header)
                        if response.status_code not in {403, 404}:
                            raise RuntimeError(
                                f"cross-principal Jellyfin query exposed a response: "
                                f"{method} {route_path} returned {response.status_code}"
                            )
                        append_compat_case(
                            f"compat.cross-principal-user-query-{credential_name}-{index_in_matrix:02d}",
                            f"{method} {route_path}",
                            {"query": {key: ("{other_user_id}" if key.casefold() == "userid" else value)
                                        for key, value in params.items()},
                             "headers": recorded_header,
                             "expected": "valid token for another viewer receives no media data"},
                            response, principal="media-browser-viewer-cross-principal",
                        )
                malformed_user_id_values = (
                    ("non-uuid", "not-a-uuid"),
                    ("invalid-version", "00000000-0000-0000-8000-000000000001"),
                    ("invalid-variant", "00000000-0000-4000-0000-000000000002"),
                    ("nonhex", "g0000000-0000-4000-8000-000000000099"),
                    ("unknown-uuid", "ffffffff-ffff-4fff-8fff-ffffffffffff"),
                )
                for credential_name, credential_header, recorded_header in (
                    ("x-emby", {"X-Emby-Token": token},
                     {"X-Emby-Token": "<media-browser-token>"}),
                    ("authorization", {"Authorization": jellyfin_authorization_header(token)},
                     {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                ):
                    for route_index, (method, route_path, concrete_path, params) in enumerate(
                        cross_principal_query_routes
                    ):
                        user_id_key = next(
                            key for key in params if key.casefold() == "userid"
                        )
                        for value_class, value in malformed_user_id_values:
                            malformed_params = {**params, user_id_key: value}
                            response = client.request(
                                method, concrete_path, params=malformed_params,
                                headers=credential_header,
                            )
                            if response.status_code not in {400, 403, 404, 422}:
                                raise RuntimeError(
                                    f"malformed user query reached a useful Jellyfin response: "
                                    f"{method} {route_path} class={value_class} "
                                    f"status={response.status_code}"
                                )
                            append_compat_case(
                                f"compat.malformed-user-query-{credential_name}-"
                                f"{route_index:02d}-{value_class}",
                                f"{method} {route_path}",
                                {"query": {
                                    key: ("<malformed-user-id>" if key.casefold() == "userid" else value)
                                    for key, value in malformed_params.items()
                                },
                                 "headers": recorded_header,
                                 "expected": "malformed or unknown user query ID returns no Jellyfin data"},
                                response,
                                principal="media-browser-viewer-invalid-query-id",
                            )
                shape_ambiguous_cases = (
                    ("compat.non-uuid-item-id-controller-jwt", "GET /Items/{item_id}", "/Items/not-a-uuid", None),
                    ("compat.emby-non-uuid-item-id-controller-jwt", "GET /emby/Items/{item_id}", "/emby/Items/not-a-uuid", None),
                    ("compat.non-uuid-user-id-controller-jwt", "GET /Users/{user_id}", "/Users/not-a-uuid", None),
                    ("compat.emby-non-uuid-user-id-controller-jwt", "GET /emby/Users/{user_id}", "/emby/Users/not-a-uuid", None),
                    ("compat.unsupported-display-preference-controller-jwt",
                     "GET /DisplayPreferences/{preference_id}", "/DisplayPreferences/unsupported",
                     {"userId": viewer.id, "client": "emby"}),
                    ("compat.emby-unsupported-display-preference-controller-jwt",
                     "GET /emby/DisplayPreferences/{preference_id}", "/emby/DisplayPreferences/unsupported",
                     {"userId": viewer.id, "client": "emby"}),
                    ("compat.unlisted-artwork-type-controller-jwt",
                     "GET /Items/{item_id}/Images/{image_type}",
                     f"/Items/{movie_id}/Images/Unlisted", None),
                    ("compat.emby-unlisted-artwork-type-controller-jwt",
                     "GET /emby/Items/{item_id}/Images/{image_type}",
                     f"/emby/Items/{movie_id}/Images/Unlisted", None),
                    ("compat.non-uuid-nested-user-item-user-path-controller-jwt",
                     "GET /Users/{user_id}/Items/{item_id}",
                     f"/Users/not-a-uuid/Items/{movie_id}", None),
                    ("compat.emby-non-uuid-nested-user-item-user-path-controller-jwt",
                     "GET /emby/Users/{user_id}/Items/{item_id}",
                     f"/emby/Users/not-a-uuid/Items/{movie_id}", None),
                    ("compat.non-uuid-nested-user-item-item-path-controller-jwt",
                     "GET /Users/{user_id}/Items/{item_id}",
                     f"/Users/{viewer.id}/Items/not-a-uuid", None),
                    ("compat.emby-non-uuid-nested-user-item-item-path-controller-jwt",
                     "GET /emby/Users/{user_id}/Items/{item_id}",
                     f"/emby/Users/{viewer.id}/Items/not-a-uuid", None),
                    ("compat.non-uuid-nested-user-data-item-path-controller-jwt",
                     "GET /Users/{user_id}/Items/{item_id}/UserData",
                     f"/Users/{viewer.id}/Items/not-a-uuid/UserData", None),
                    ("compat.emby-non-uuid-nested-user-data-item-path-controller-jwt",
                     "GET /emby/Users/{user_id}/Items/{item_id}/UserData",
                     f"/emby/Users/{viewer.id}/Items/not-a-uuid/UserData", None),
                    ("compat.non-uuid-useritems-item-path-controller-jwt",
                     "GET /UserItems/{item_id}/UserData",
                     "/UserItems/not-a-uuid/UserData", {"userId": viewer.id}),
                    ("compat.emby-non-uuid-useritems-item-path-controller-jwt",
                     "GET /emby/UserItems/{item_id}/UserData",
                     "/emby/UserItems/not-a-uuid/UserData", {"userId": viewer.id}),
                )
                for case_id, route, path, params in shape_ambiguous_cases:
                    fallback_response = client.get(
                        path, params=params,
                        headers={"Authorization": f"Bearer {alice}"},
                    )
                    append_compat_case(
                        case_id, route,
                        {"query": {
                            key: ("<viewer-id>" if key == "userId" else value)
                            for key, value in (params or {}).items()
                        } or None,
                         "headers": {"Authorization": "Bearer <controller-jwt>"},
                         "expected": "legacy Ozma-auth fallthrough returns no useful Jellyfin result"},
                        fallback_response, principal="controller-jwt-fallback",
                    )
                for case_id, method, route, path, params, request_body in dynamic_path_fallback_cases:
                    response = client.request(
                        method, path, params=params, json=request_body,
                        headers={"Authorization": f"Bearer {alice}"},
                    )
                    response_type = response.headers.get("content-type", "").casefold()
                    response_body = response.json() if response.content and "json" in response_type else None
                    if (
                        response.status_code not in {401, 403, 404}
                        or response_type.startswith(("video/", "audio/", "image/"))
                        or (isinstance(response_body, dict)
                            and set(response_body) - {"error", "detail", "auth_enabled"})
                    ):
                        raise RuntimeError(
                            f"controller-JWT dynamic path fallthrough returned useful data: "
                            f"{route} status={response.status_code} type={response_type}"
                        )
                    append_compat_case(
                        f"compat.dynamic-{case_id}-controller-jwt", route,
                        {"query": ({key: ("<viewer-id>" if key.casefold() == "userid" else value)
                                    for key, value in params.items()} if params else None),
                         **({"json": {key: ("<viewer-id>" if key.casefold() == "userid" else value)
                                      for key, value in request_body.items()}} if request_body else {}),
                         "headers": {"Authorization": "Bearer <controller-jwt>"},
                         "expected": "controller JWT fallthrough exposes no Jellyfin media data"},
                        response, principal="controller-jwt-fallback",
                    )
                for credential_name, credential_header, recorded_header in (
                    ("x-emby", {"X-Emby-Token": token},
                     {"X-Emby-Token": "<media-browser-token>"}),
                    ("authorization", {"Authorization": jellyfin_authorization_header(token)},
                     {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                ):
                    for index_in_matrix, (_case_id, route, path, params) in enumerate(shape_ambiguous_cases):
                        response = client.get(path, params=params, headers=credential_header)
                        if response.status_code not in {401, 403, 404}:
                            raise RuntimeError(
                                f"shape-ambiguous Jellyfin path returned media with a valid token: "
                                f"{route} returned {response.status_code}"
                            )
                        response_type = response.headers.get("content-type", "").casefold()
                        body = response.json() if response.content and "json" in response_type else None
                        if response_type.startswith(("video/", "audio/", "image/")) or (
                            isinstance(body, dict) and set(body) - {"error", "detail", "auth_enabled"}
                        ):
                            raise RuntimeError(
                                f"shape-ambiguous Jellyfin path returned unexpected error representation: "
                                f"{route} status={response.status_code} type={response_type} "
                                f"keys={sorted(body) if isinstance(body, dict) else None}"
                            )
                        append_compat_case(
                            f"compat.shape-fallback-valid-{credential_name}-{index_in_matrix:02d}",
                            route,
                            {"query": {
                                key: ("<viewer-id>" if key == "userId" else value)
                                for key, value in (params or {}).items()
                            } or None,
                             "headers": recorded_header,
                             "expected": "valid MediaBrowser token receives no useful result for shape-ambiguous route"},
                            response, principal="media-browser-viewer-fallback",
                        )
                    for case_id, method, route, path, params, request_body in dynamic_path_fallback_cases:
                        response = client.request(
                            method, path, params=params, json=request_body,
                            headers=credential_header,
                        )
                        response_type = response.headers.get("content-type", "").casefold()
                        response_body = response.json() if response.content and "json" in response_type else None
                        if (
                            response.status_code not in {401, 403, 404}
                            or response_type.startswith(("video/", "audio/", "image/"))
                            or (isinstance(response_body, dict)
                                and set(response_body) - {"error", "detail", "auth_enabled"})
                        ):
                            raise RuntimeError(
                                f"MediaBrowser credential reached dynamic path fallthrough: "
                                f"{route} status={response.status_code} type={response_type}"
                            )
                        append_compat_case(
                            f"compat.dynamic-{case_id}-valid-mb-{credential_name}", route,
                            {"query": ({key: ("<viewer-id>" if key.casefold() == "userid" else value)
                                        for key, value in params.items()} if params else None),
                             **({"json": {key: ("<viewer-id>" if key.casefold() == "userid" else value)
                                          for key, value in request_body.items()}} if request_body else {}),
                             "headers": recorded_header,
                             "expected": "valid MediaBrowser credential still gets no data on an unprotected shape"},
                            response, principal="media-browser-viewer-fallback",
                        )
                compat_requests = [
                    ("compat.public-info", "GET", "/System/Info/Public", "/System/Info/Public", None, None),
                    ("compat.emby-public-info", "GET", "/emby/System/Info/Public", "/emby/System/Info/Public", None, None),
                    ("compat.public-users", "GET", "/users/public", "/users/public", None, None),
                    ("compat.capital-public-users", "GET", "/Users/Public", "/Users/Public", None, None),
                    ("compat.emby-public-users", "GET", "/emby/Users/Public", "/emby/Users/Public", None, None),
                    ("compat.quick-connect", "GET", "/QuickConnect/Enabled", "/QuickConnect/Enabled", None, None),
                    ("compat.emby-quick-connect", "GET", "/emby/QuickConnect/Enabled", "/emby/QuickConnect/Enabled", None, None),
                    ("compat.branding", "GET", "/Branding/Configuration", "/Branding/Configuration", None, None),
                    ("compat.emby-branding", "GET", "/emby/Branding/Configuration", "/emby/Branding/Configuration", None, None),
                    ("compat.system-info", "GET", "/System/Info", "/System/Info", None, emby_headers),
                    ("compat.emby-system-info", "GET", "/emby/System/Info", "/emby/System/Info", None, emby_headers),
                    ("compat.system-endpoint", "GET", "/System/Endpoint", "/System/Endpoint", None, emby_headers),
                    ("compat.emby-system-endpoint", "GET", "/emby/System/Endpoint", "/emby/System/Endpoint", None, emby_headers),
                    ("compat.display-preferences", "GET", "/DisplayPreferences/{preference_id}", "/DisplayPreferences/usersettings", {"userId": viewer.id, "client": "emby"}, emby_headers),
                    ("compat.emby-display-preferences", "GET", "/emby/DisplayPreferences/{preference_id}", "/emby/DisplayPreferences/usersettings", {"userId": viewer.id, "client": "emby"}, emby_headers),
                    ("compat.get-user", "GET", "/Users/{user_id}", f"/Users/{viewer.id}", None, emby_headers),
                    ("compat.emby-get-user", "GET", "/emby/Users/{user_id}", f"/emby/Users/{viewer.id}", None, emby_headers),
                    ("compat.users-me", "GET", "/Users/Me", "/Users/Me", None, emby_headers),
                    ("compat.emby-users-me", "GET", "/emby/Users/Me", "/emby/Users/Me", None, emby_headers),
                    ("compat.user-views", "GET", "/Users/{user_id}/Views", f"/Users/{viewer.id}/Views", None, emby_headers),
                    ("compat.emby-user-views", "GET", "/emby/Users/{user_id}/Views", f"/emby/Users/{viewer.id}/Views", None, emby_headers),
                    ("compat.all-user-views", "GET", "/UserViews", "/UserViews", {"userId": viewer.id}, emby_headers),
                    ("compat.emby-user-views", "GET", "/emby/UserViews", "/emby/UserViews", {"userId": viewer.id}, emby_headers),
                    ("compat.syncplay-list", "GET", "/SyncPlay/List", "/SyncPlay/List", None, emby_headers),
                    ("compat.emby-syncplay-list", "GET", "/emby/SyncPlay/List", "/emby/SyncPlay/List", None, emby_headers),
                    ("compat.items", "GET", "/Items", "/Items", {"ParentId": movie_view["Id"], "Limit": 10}, emby_headers),
                    ("compat.emby-items", "GET", "/emby/Items", "/emby/Items", {"ParentId": movie_view["Id"], "Limit": 10}, emby_headers),
                    ("compat.user-items", "GET", "/Users/{user_id}/Items", f"/Users/{viewer.id}/Items", {"ParentId": movie_view["Id"], "Limit": 10}, emby_headers),
                    ("compat.emby-user-items", "GET", "/emby/Users/{user_id}/Items", f"/emby/Users/{viewer.id}/Items", {"ParentId": movie_view["Id"], "Limit": 10}, emby_headers),
                    ("compat.latest-items", "GET", "/Items/Latest", "/Items/Latest", {"userId": viewer.id, "parentId": movie_view["Id"], "limit": 10}, emby_headers),
                    ("compat.emby-latest-items", "GET", "/emby/Items/Latest", "/emby/Items/Latest", {"userId": viewer.id, "parentId": movie_view["Id"], "limit": 10}, emby_headers),
                    ("compat.item-filters", "GET", "/Items/Filters", "/Items/Filters", {"userId": viewer.id, "parentId": movie_view["Id"]}, emby_headers),
                    ("compat.item-filters2", "GET", "/Items/Filters2", "/Items/Filters2", {"userId": viewer.id, "parentId": movie_view["Id"]}, emby_headers),
                    ("compat.emby-item-filters2", "GET", "/emby/Items/Filters2", "/emby/Items/Filters2", {"userId": viewer.id, "parentId": movie_view["Id"]}, emby_headers),
                    ("compat.emby-item-filters", "GET", "/emby/Items/Filters", "/emby/Items/Filters", {"userId": viewer.id, "parentId": movie_view["Id"]}, emby_headers),
                    ("compat.studios", "GET", "/Studios", "/Studios", {"userId": viewer.id, "parentId": movie_view["Id"]}, emby_headers),
                    ("compat.emby-studios", "GET", "/emby/Studios", "/emby/Studios", {"userId": viewer.id, "parentId": movie_view["Id"]}, emby_headers),
                    ("compat.resume-items", "GET", "/UserItems/Resume", "/UserItems/Resume", {"userId": viewer.id, "limit": 12}, emby_headers),
                    ("compat.emby-resume-items", "GET", "/emby/UserItems/Resume", "/emby/UserItems/Resume", {"userId": viewer.id, "limit": 12}, emby_headers),
                    ("compat.next-up", "GET", "/Shows/NextUp", "/Shows/NextUp", {"userId": viewer.id}, emby_headers),
                    ("compat.emby-next-up", "GET", "/emby/Shows/NextUp", "/emby/Shows/NextUp", {"userId": viewer.id}, emby_headers),
                    ("compat.item-detail", "GET", "/Items/{item_id}", f"/Items/{movie_id}", None, emby_headers),
                    ("compat.user-item-detail", "GET", "/Users/{user_id}/Items/{item_id}", f"/Users/{viewer.id}/Items/{movie_id}", None, emby_headers),
                    ("compat.item-intros", "GET", "/Users/{user_id}/Items/{item_id}/Intros", f"/Users/{viewer.id}/Items/{movie_id}/Intros", None, emby_headers),
                    ("compat.item-ancestors", "GET", "/Items/{item_id}/Ancestors", f"/Items/{movie_id}/Ancestors", {"userId": viewer.id}, emby_headers),
                    ("compat.item-theme-media", "GET", "/Items/{item_id}/ThemeMedia", f"/Items/{movie_id}/ThemeMedia", {"userId": viewer.id}, emby_headers),
                    ("compat.item-similar", "GET", "/Items/{item_id}/Similar", f"/Items/{movie_id}/Similar", {"userId": viewer.id}, emby_headers),
                    ("compat.item-collections", "GET", "/Items/{item_id}/Collections", f"/Items/{movie_id}/Collections", {"userId": viewer.id}, emby_headers),
                    ("compat.item-user-data", "GET", "/UserItems/{item_id}/UserData", f"/UserItems/{movie_id}/UserData", {"userId": viewer.id}, emby_headers),
                    ("compat.emby-item-detail", "GET", "/emby/Items/{item_id}", f"/emby/Items/{movie_id}", None, emby_headers),
                    ("compat.emby-user-item-detail", "GET", "/emby/Users/{user_id}/Items/{item_id}", f"/emby/Users/{viewer.id}/Items/{movie_id}", None, emby_headers),
                    ("compat.emby-item-intros", "GET", "/emby/Users/{user_id}/Items/{item_id}/Intros", f"/emby/Users/{viewer.id}/Items/{movie_id}/Intros", None, emby_headers),
                    ("compat.emby-item-ancestors", "GET", "/emby/Items/{item_id}/Ancestors", f"/emby/Items/{movie_id}/Ancestors", {"userId": viewer.id}, emby_headers),
                    ("compat.emby-item-theme-media", "GET", "/emby/Items/{item_id}/ThemeMedia", f"/emby/Items/{movie_id}/ThemeMedia", {"userId": viewer.id}, emby_headers),
                    ("compat.emby-item-similar", "GET", "/emby/Items/{item_id}/Similar", f"/emby/Items/{movie_id}/Similar", {"userId": viewer.id}, emby_headers),
                    ("compat.emby-item-collections", "GET", "/emby/Items/{item_id}/Collections", f"/emby/Items/{movie_id}/Collections", {"userId": viewer.id}, emby_headers),
                    ("compat.emby-item-user-data", "GET", "/emby/UserItems/{item_id}/UserData", f"/emby/UserItems/{movie_id}/UserData", {"userId": viewer.id}, emby_headers),
                    ("compat.user-item-user-data", "GET", "/Users/{user_id}/Items/{item_id}/UserData", f"/Users/{viewer.id}/Items/{movie_id}/UserData", None, emby_headers),
                    ("compat.emby-user-item-user-data", "GET", "/emby/Users/{user_id}/Items/{item_id}/UserData", f"/emby/Users/{viewer.id}/Items/{movie_id}/UserData", None, emby_headers),
                    ("compat.item-artwork", "GET", "/Items/{item_id}/Images/{image_type}", f"/Items/{movie_id}/Images/Primary", None, emby_headers),
                    ("compat.item-artwork-indexed", "GET", "/Items/{item_id}/Images/{image_type}/{image_index}", f"/Items/{movie_id}/Images/Primary/0", None, emby_headers),
                    ("compat.emby-item-artwork", "GET", "/emby/Items/{item_id}/Images/{image_type}", f"/emby/Items/{movie_id}/Images/Primary", None, emby_headers),
                    ("compat.emby-item-artwork-indexed", "GET", "/emby/Items/{item_id}/Images/{image_type}/{image_index}", f"/emby/Items/{movie_id}/Images/Primary/0", None, emby_headers),
                    ("compat.bitrate-sample", "GET", "/Playback/BitrateTest", "/Playback/BitrateTest", {"Size": 4096}, emby_headers),
                    ("compat.emby-bitrate-sample", "GET", "/emby/Playback/BitrateTest", "/emby/Playback/BitrateTest", {"Size": 4096}, emby_headers),
                ]
                for case_id, method, route_template, path, params, headers in compat_requests:
                    response = client.request(method, path, params=params, headers=headers or {})
                    clean_params = _scrub(params) if params else None
                    if clean_params:
                        clean_params = {k: ("{user_id}" if v == viewer.id else v) for k, v in clean_params.items()}
                    body = response.json() if response.content and "json" in response.headers.get("content-type", "") else None
                    response_body = (
                        {"json": _scrub(body)} if body is not None else
                        {"binary": {"size_bytes": len(response.content), "sha256": hashlib.sha256(response.content).hexdigest(),
                                    "content_type": response.headers.get("content-type", "")}} if response.content else {}
                    )
                    cases.append({
                        "id": case_id,
                        "route": f"{method} {route_template}",
                        "principal": "media-browser-viewer" if headers else "anonymous",
                        "request": {"query": clean_params} if clean_params else {},
                        "response": {"status": response.status_code, **response_body},
                    })
                bitrate_query_cases = (
                    ("minimum", "1", 200),
                    ("maximum", "5000000", 200),
                    ("zero", "0", 400),
                    ("negative", "-1", 400),
                    ("non-integer", "invalid", 400),
                    ("above-limit", "5000001", 400),
                )
                for alias, bitrate_path, bitrate_route in (
                    ("canonical", "/Playback/BitrateTest", "GET /Playback/BitrateTest"),
                    ("emby", "/emby/Playback/BitrateTest", "GET /emby/Playback/BitrateTest"),
                ):
                    for credential, bitrate_headers, recorded_header in (
                        ("x-emby-token", emby_headers,
                         {"X-Emby-Token": "<media-browser-token>"}),
                        ("authorization", auth_headers,
                         {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                    ):
                        for shape, size, expected_status in bitrate_query_cases:
                            bitrate_response = client.get(
                                bitrate_path, params={"Size": size}, headers=bitrate_headers,
                            )
                            if bitrate_response.status_code != expected_status:
                                raise RuntimeError(
                                    f"bitrate Size={shape} returned HTTP "
                                    f"{bitrate_response.status_code}, expected {expected_status}"
                                )
                            append_compat_case(
                                f"compat.{alias}-bitrate-size-{shape}-{credential}",
                                bitrate_route,
                                {"query": {"Size": size}, "headers": recorded_header},
                                bitrate_response,
                            )
                catalog_query_cases = (
                    ("start-index-negative", {"StartIndex": "-1"}, 422),
                    ("start-index-over-limit", {"StartIndex": "10001"}, 422),
                    ("start-index-non-integer", {"StartIndex": "invalid"}, 422),
                    ("limit-zero", {"Limit": "0"}, 422),
                    ("limit-over-maximum", {"Limit": "101"}, 422),
                    ("limit-non-integer", {"Limit": "invalid"}, 422),
                    ("search-term-over-maximum", {"SearchTerm": "a" * 201}, 422),
                    ("unsupported-item-type", {"IncludeItemTypes": "Movie,NotAType"}, 422),
                    ("unknown-parent-view", {"ParentId": "not-a-library-view"}, 404),
                )
                catalog_query_routes = (
                    ("items", "/Items", "GET /Items"),
                    ("emby-items", "/emby/Items", "GET /emby/Items"),
                    ("user-items", f"/Users/{viewer.id}/Items", "GET /Users/{user_id}/Items"),
                    ("emby-user-items", f"/emby/Users/{viewer.id}/Items",
                     "GET /emby/Users/{user_id}/Items"),
                )
                for route_name, catalog_path, catalog_route in catalog_query_routes:
                    for credential, catalog_headers, recorded_header in (
                        ("x-emby-token", emby_headers,
                         {"X-Emby-Token": "<media-browser-token>"}),
                        ("authorization", auth_headers,
                         {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                    ):
                        for shape, query, expected_status in catalog_query_cases:
                            catalog_response = client.get(
                                catalog_path, params=query, headers=catalog_headers,
                            )
                            if catalog_response.status_code != expected_status:
                                raise RuntimeError(
                                    f"catalog query {shape} on {route_name} returned "
                                    f"HTTP {catalog_response.status_code}, expected {expected_status}"
                                )
                            append_compat_case(
                                f"compat.catalog-query-{shape}-{route_name}-{credential}",
                                catalog_route,
                                {"query": query, "headers": recorded_header},
                                catalog_response,
                            )
                capability_body = {"PlayableMediaTypes": "Video"}
                capability_response = client.post(
                    "/Sessions/Capabilities/Full", json=capability_body, headers=emby_headers,
                )
                cases.append({
                    "id": "compat.session-capabilities", "route": "POST /Sessions/Capabilities/Full",
                    "principal": "media-browser-viewer", "request": {"json": capability_body},
                    "response": {"status": capability_response.status_code},
                })
                emby_capability_response = client.post(
                    "/emby/Sessions/Capabilities/Full", json=capability_body, headers=emby_headers,
                )
                append_compat_case(
                    "compat.emby-session-capabilities", "POST /emby/Sessions/Capabilities/Full",
                    {"json": capability_body}, emby_capability_response,
                )
                for capability_id, capability_path, capability_route, capability_headers, recorded_header in (
                    ("compat.authorization-session-capabilities", "/Sessions/Capabilities/Full",
                     "POST /Sessions/Capabilities/Full", auth_headers,
                     {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                    ("compat.emby.authorization-session-capabilities", "/emby/Sessions/Capabilities/Full",
                     "POST /emby/Sessions/Capabilities/Full", auth_headers,
                     {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                ):
                    capability_response = client.post(
                        capability_path, json=capability_body, headers=capability_headers,
                    )
                    append_compat_case(
                        capability_id, capability_route,
                        {"json": capability_body, "headers": recorded_header}, capability_response,
                    )
                oversized_capability_body = b"x" * (64 * 1024 + 1)
                oversized_body_digest = hashlib.sha256(oversized_capability_body).hexdigest()
                for capability_id, capability_path, capability_route, capability_headers, recorded_header in (
                    ("compat.session-capabilities-oversized-x-emby-token",
                     "/Sessions/Capabilities/Full", "POST /Sessions/Capabilities/Full",
                     emby_headers, {"X-Emby-Token": "<media-browser-token>"}),
                    ("compat.emby-session-capabilities-oversized-x-emby-token",
                     "/emby/Sessions/Capabilities/Full", "POST /emby/Sessions/Capabilities/Full",
                     emby_headers, {"X-Emby-Token": "<media-browser-token>"}),
                    ("compat.session-capabilities-oversized-authorization",
                     "/Sessions/Capabilities/Full", "POST /Sessions/Capabilities/Full",
                     auth_headers, {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                    ("compat.emby-session-capabilities-oversized-authorization",
                     "/emby/Sessions/Capabilities/Full", "POST /emby/Sessions/Capabilities/Full",
                     auth_headers, {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                ):
                    oversized_response = client.post(
                        capability_path, content=oversized_capability_body,
                        headers={**capability_headers, "Content-Type": "application/json"},
                    )
                    if oversized_response.status_code != 413:
                        raise RuntimeError(
                            f"oversized session capabilities body returned "
                            f"HTTP {oversized_response.status_code}, expected 413"
                        )
                    append_compat_case(
                        capability_id, capability_route,
                        {"body_bytes": len(oversized_capability_body),
                         "body_sha256": oversized_body_digest,
                         "headers": recorded_header},
                        oversized_response,
                    )
                maximum_capability_body = b"x" * (64 * 1024)
                maximum_body_digest = hashlib.sha256(maximum_capability_body).hexdigest()
                for capability_id, capability_path, capability_route, capability_headers, recorded_header in (
                    ("compat.session-capabilities-maximum-x-emby-token",
                     "/Sessions/Capabilities/Full", "POST /Sessions/Capabilities/Full",
                     emby_headers, {"X-Emby-Token": "<media-browser-token>"}),
                    ("compat.emby-session-capabilities-maximum-x-emby-token",
                     "/emby/Sessions/Capabilities/Full", "POST /emby/Sessions/Capabilities/Full",
                     emby_headers, {"X-Emby-Token": "<media-browser-token>"}),
                    ("compat.session-capabilities-maximum-authorization",
                     "/Sessions/Capabilities/Full", "POST /Sessions/Capabilities/Full",
                     auth_headers, {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                    ("compat.emby-session-capabilities-maximum-authorization",
                     "/emby/Sessions/Capabilities/Full", "POST /emby/Sessions/Capabilities/Full",
                     auth_headers, {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                ):
                    maximum_response = client.post(
                        capability_path, content=maximum_capability_body,
                        headers={**capability_headers, "Content-Type": "application/json"},
                    )
                    if maximum_response.status_code != 204:
                        raise RuntimeError(
                            f"64 KiB session capabilities body returned "
                            f"HTTP {maximum_response.status_code}, expected 204"
                        )
                    append_compat_case(
                        capability_id, capability_route,
                        {"body_bytes": len(maximum_capability_body),
                         "body_sha256": maximum_body_digest,
                         "headers": recorded_header},
                        maximum_response,
                    )
                sessions = client.get("/Sessions", headers=emby_headers)
                cases.append({
                    "id": "compat.sessions-empty", "route": "GET /Sessions",
                    "principal": "media-browser-viewer", "request": {},
                    "response": {"status": sessions.status_code, "json": _scrub(sessions.json())},
                })
                direct_profile = {"DirectPlayProfiles": [{
                    "Type": "Video", "Container": "mp4", "VideoCodec": "h264", "AudioCodec": "aac",
                }]}
                for prefix, route_prefix, request_headers, recorded_header in (
                    ("compat", "", emby_headers, {"X-Emby-Token": "<media-browser-token>"}),
                    ("compat.authorization", "", auth_headers,
                     {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                    ("compat.emby", "/emby", emby_headers, {"X-Emby-Token": "<media-browser-token>"}),
                    ("compat.emby.authorization", "/emby", auth_headers,
                     {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                ):
                    playback_path = f"{route_prefix}/Items/{movie_id}/PlaybackInfo"
                    playback_route = f"POST {route_prefix}/Items/{{item_id}}/PlaybackInfo"
                    playback_body = {"UserId": viewer.id, "DeviceProfile": direct_profile}
                    playback = client.post(playback_path, json=playback_body, headers=request_headers)
                    if playback.status_code != 200:
                        raise RuntimeError(f"synthetic PlaybackInfo failed: {route_prefix or '/'} {playback.status_code} {playback.text[:200]}")
                    playback_payload = playback.json()
                    append_compat_case(
                        f"{prefix}.playback-info", playback_route,
                        {"json": {"UserId": "{user_id}", "DeviceProfile": direct_profile},
                         "headers": recorded_header}, playback,
                    )
                    original_route_probe = routing.probe.probe_local_file
                    active_sessions_before_probe_failure = compat.active_playback_sessions(
                        viewer.id, token,
                    )

                    def fail_playback_probe(_path):
                        raise RuntimeError("synthetic M0 ffprobe failure")

                    routing.probe.probe_local_file = fail_playback_probe
                    try:
                        probe_failure_response = client.post(
                            playback_path, json=playback_body, headers=request_headers,
                        )
                    finally:
                        routing.probe.probe_local_file = original_route_probe
                    if (
                        probe_failure_response.status_code != 404
                        or probe_failure_response.json().get("detail")
                        != "Verified media format is unavailable"
                        or len(compat.active_playback_sessions(viewer.id, token))
                        != len(active_sessions_before_probe_failure)
                    ):
                        raise RuntimeError(
                            "PlaybackInfo exposed a source or left a session after ffprobe failure: "
                            f"{route_prefix or '/'} {probe_failure_response.status_code}"
                        )
                    append_compat_case(
                        f"{prefix}.playback-info-probe-failure",
                        playback_route,
                        {"json": {"UserId": "{user_id}", "DeviceProfile": direct_profile},
                         "headers": recorded_header,
                         "expected": "ffprobe failure returns 404 and creates no playback session"},
                        probe_failure_response,
                    )
                    local_adapter.unavailable_item_ids.add("item-example-1")
                    unavailable_playback_response = client.post(
                        playback_path,
                        json={"UserId": viewer.id, "DeviceProfile": direct_profile},
                        headers=request_headers,
                    )
                    local_adapter.unavailable_item_ids.remove("item-example-1")
                    if unavailable_playback_response.status_code != 404:
                        raise RuntimeError(
                            "PlaybackInfo did not fail closed when its provider source "
                            f"disappeared: {route_prefix or '/'} "
                            f"{unavailable_playback_response.status_code}"
                        )
                    append_compat_case(
                        f"{prefix}.playback-info-provider-source-unavailable",
                        playback_route,
                        {"json": {"UserId": "{user_id}", "DeviceProfile": direct_profile},
                         "headers": recorded_header,
                         "expected": "authorized PlaybackInfo returns 404 when the provider source disappears"},
                        unavailable_playback_response,
                    )
                    wrong_user_playback = client.post(
                        playback_path,
                        json={"UserId": other_viewer.id, "DeviceProfile": direct_profile},
                        headers=request_headers,
                    )
                    if wrong_user_playback.status_code != 404:
                        raise RuntimeError(
                            f"PlaybackInfo accepted another viewer's user id: "
                            f"{route_prefix or '/'} status={wrong_user_playback.status_code}"
                        )
                    append_compat_case(
                        f"{prefix}.playback-info-cross-principal-denied", playback_route,
                        {"json": {"UserId": "{other_user_id}", "DeviceProfile": direct_profile},
                         "headers": recorded_header,
                         "expected": "playback-info user must match the token principal"},
                        wrong_user_playback,
                    )
                    for value_class, invalid_user_id in (
                        ("non-uuid", "not-a-uuid"),
                        ("invalid-version", "00000000-0000-0000-8000-000000000001"),
                        ("invalid-variant", "00000000-0000-4000-0000-000000000002"),
                        ("nonhex", "g0000000-0000-4000-8000-000000000099"),
                        ("unknown-uuid", "ffffffff-ffff-4fff-8fff-ffffffffffff"),
                    ):
                        malformed_user_playback = client.post(
                            playback_path,
                            json={"UserId": invalid_user_id, "DeviceProfile": direct_profile},
                            headers=request_headers,
                        )
                        if malformed_user_playback.status_code != 404:
                            raise RuntimeError(
                                f"PlaybackInfo accepted malformed user id class {value_class}: "
                                f"{route_prefix or '/'} status={malformed_user_playback.status_code}"
                            )
                        append_compat_case(
                            f"{prefix}.playback-info-user-id-{value_class}-denied",
                            playback_route,
                            {"json": {"UserId": "<invalid-user-id>",
                                      "DeviceProfile": direct_profile},
                             "headers": recorded_header,
                             "expected": "malformed or unknown PlaybackInfo user ID returns 404 before media data"},
                            malformed_user_playback,
                        )
                    playback_body_shape_vectors = (
                        ("missing-device-profile", {"UserId": viewer.id}),
                        ("device-profile-list", {"UserId": viewer.id, "DeviceProfile": []}),
                        ("device-profile-string", {"UserId": viewer.id, "DeviceProfile": "invalid"}),
                        ("enable-direct-play-list", {
                            "UserId": viewer.id, "DeviceProfile": direct_profile,
                            "EnableDirectPlay": [],
                        }),
                        ("enable-transcoding-object", {
                            "UserId": viewer.id, "DeviceProfile": direct_profile,
                            "EnableTranscoding": {},
                        }),
                    )
                    playback_sessions_before_body_shapes = compat.active_playback_sessions(
                        viewer.id, token,
                    )
                    for value_class, malformed_body in playback_body_shape_vectors:
                        malformed_playback = client.post(
                            playback_path,
                            json=malformed_body,
                            headers=request_headers,
                        )
                        if malformed_playback.status_code != 422:
                            raise RuntimeError(
                                f"PlaybackInfo accepted malformed body class {value_class}: "
                                f"{route_prefix or '/'} status={malformed_playback.status_code}"
                            )
                        if compat.active_playback_sessions(viewer.id, token) != playback_sessions_before_body_shapes:
                            raise RuntimeError(
                                f"PlaybackInfo malformed body class {value_class} created or changed a session: "
                                f"{route_prefix or '/'}"
                            )
                        recorded_body = {
                            key: "{user_id}" if key == "UserId" and value == viewer.id else value
                            for key, value in malformed_body.items()
                        }
                        append_compat_case(
                            f"{prefix}.playback-info-body-{value_class}-rejected",
                            playback_route,
                            {"json": recorded_body, "headers": recorded_header,
                             "expected": "malformed PlaybackInfo body shape returns 422 without creating a playback session"},
                            malformed_playback,
                        )
                    playback_boolean_vectors = (
                        ("direct-play-zero-coerces-false", "EnableDirectPlay", 0, "no-compatible-stream"),
                        ("direct-play-string-false-coerces-false", "EnableDirectPlay", "false", "no-compatible-stream"),
                        ("transcoding-zero-coerces-false", "EnableTranscoding", 0, "no-compatible-stream"),
                        ("transcoding-string-false-coerces-false", "EnableTranscoding", "false", "no-compatible-stream"),
                        ("direct-play-null-rejected", "EnableDirectPlay", None, "invalid"),
                        ("direct-play-list-rejected", "EnableDirectPlay", [], "invalid"),
                        ("direct-play-object-rejected", "EnableDirectPlay", {}, "invalid"),
                        ("transcoding-null-rejected", "EnableTranscoding", None, "invalid"),
                        ("transcoding-list-rejected", "EnableTranscoding", [], "invalid"),
                        ("transcoding-object-rejected", "EnableTranscoding", {}, "invalid"),
                    )
                    for value_class, field, value, expected in playback_boolean_vectors:
                        boolean_body = {
                            "UserId": viewer.id,
                            "DeviceProfile": {},
                            "EnableDirectPlay": False,
                            "EnableTranscoding": False,
                        }
                        boolean_body[field] = value
                        before_boolean_case = compat.active_playback_sessions(
                            viewer.id, token,
                        )
                        boolean_response = client.post(
                            playback_path,
                            json=boolean_body,
                            headers=request_headers,
                        )
                        if expected == "no-compatible-stream":
                            payload = boolean_response.json()
                            if (
                                boolean_response.status_code != 200
                                or payload.get("ErrorCode") != "NoCompatibleStream"
                                or payload.get("MediaSources") != []
                            ):
                                raise RuntimeError(
                                    f"PlaybackInfo boolean coercion changed for {value_class}: "
                                    f"{route_prefix or '/'} status={boolean_response.status_code}"
                                )
                        elif boolean_response.status_code != 422:
                            raise RuntimeError(
                                f"PlaybackInfo accepted invalid boolean value {value_class}: "
                                f"{route_prefix or '/'} status={boolean_response.status_code}"
                            )
                        if compat.active_playback_sessions(viewer.id, token) != before_boolean_case:
                            raise RuntimeError(
                                f"PlaybackInfo boolean case {value_class} created or changed a session: "
                                f"{route_prefix or '/'}"
                            )
                        recorded_boolean_body = {
                            **boolean_body,
                            "UserId": "{user_id}",
                        }
                        append_compat_case(
                            f"{prefix}.playback-info-boolean-{value_class}",
                            playback_route,
                            {
                                "json": recorded_boolean_body,
                                "headers": recorded_header,
                                "expected": (
                                    "Pydantic-compatible false coercion reaches NoCompatibleStream "
                                    "without creating a session"
                                    if expected == "no-compatible-stream"
                                    else "null or container boolean value returns 422 without creating a session"
                                ),
                            },
                            boolean_response,
                        )
                    direct_play_profiles = direct_profile["DirectPlayProfiles"]
                    playback_profile_shape_vectors = (
                        ("direct-play-profiles-string", {"DirectPlayProfiles": "invalid"}),
                        ("direct-play-profile-string", {"DirectPlayProfiles": ["invalid"]}),
                        ("direct-play-profile-empty-object", {"DirectPlayProfiles": [{}]}),
                        ("codec-profiles-string", {
                            "DirectPlayProfiles": direct_play_profiles,
                            "CodecProfiles": "invalid",
                        }),
                        ("codec-profile-string", {
                            "DirectPlayProfiles": direct_play_profiles,
                            "CodecProfiles": ["invalid"],
                        }),
                        ("codec-profile-wrong-type", {
                            "DirectPlayProfiles": direct_play_profiles,
                            "CodecProfiles": [{"Type": "Audio", "Codec": "h264"}],
                        }),
                        ("codec-profile-conditions-string", {
                            "DirectPlayProfiles": direct_play_profiles,
                            "CodecProfiles": [{"Type": "Video", "Conditions": "invalid"}],
                        }),
                        ("codec-profile-condition-string", {
                            "DirectPlayProfiles": direct_play_profiles,
                            "CodecProfiles": [{"Type": "Video", "Conditions": ["invalid"]}],
                        }),
                        ("direct-play-profiles-over-limit", {
                            "DirectPlayProfiles": direct_play_profiles * 65,
                        }),
                        ("codec-profiles-over-limit", {
                            "DirectPlayProfiles": direct_play_profiles,
                            "CodecProfiles": [{"Type": "Video"}] * 129,
                        }),
                    )
                    for value_class, malformed_profile in playback_profile_shape_vectors:
                        before_profile_case = compat.active_playback_sessions(
                            viewer.id, token,
                        )
                        profile_response = client.post(
                            playback_path,
                            json={
                                "UserId": viewer.id,
                                "DeviceProfile": malformed_profile,
                                "EnableDirectPlay": True,
                                "EnableTranscoding": False,
                            },
                            headers=request_headers,
                        )
                        payload = profile_response.json()
                        if (
                            profile_response.status_code != 200
                            or payload.get("ErrorCode") != "NoCompatibleStream"
                            or payload.get("MediaSources") != []
                        ):
                            raise RuntimeError(
                                f"PlaybackInfo malformed DeviceProfile exposed a source: "
                                f"{value_class} {route_prefix or '/'} "
                                f"status={profile_response.status_code}"
                            )
                        if compat.active_playback_sessions(viewer.id, token) != before_profile_case:
                            raise RuntimeError(
                                f"PlaybackInfo DeviceProfile {value_class} created or changed a session: "
                                f"{route_prefix or '/'}"
                            )
                        append_compat_case(
                            f"{prefix}.playback-info-profile-{value_class}",
                            playback_route,
                            {
                                "json": {
                                    "UserId": "{user_id}",
                                    "DeviceProfile": malformed_profile,
                                    "EnableDirectPlay": True,
                                    "EnableTranscoding": False,
                                },
                                "headers": recorded_header,
                                "expected": "malformed or oversized nested profile yields no source and creates no playback session",
                            },
                            profile_response,
                        )
                    wrong_source_playback = client.post(
                        playback_path,
                        json={"UserId": viewer.id, "MediaSourceId": "other-item",
                              "DeviceProfile": direct_profile},
                        headers=request_headers,
                    )
                    if wrong_source_playback.status_code != 404:
                        raise RuntimeError(
                            f"PlaybackInfo accepted a different media-source id: "
                            f"{route_prefix or '/'} status={wrong_source_playback.status_code}"
                        )
                    append_compat_case(
                        f"{prefix}.playback-info-source-id-mismatch-denied", playback_route,
                        {"json": {"UserId": "{user_id}", "MediaSourceId": "{other_item_id}",
                                  "DeviceProfile": direct_profile},
                         "headers": recorded_header,
                         "expected": "media source id must match the routed item id"},
                        wrong_source_playback,
                    )
                    incompatible_playback = client.post(
                        playback_path,
                        json={"UserId": viewer.id, "DeviceProfile": {},
                              "EnableDirectPlay": False, "EnableTranscoding": False},
                        headers=request_headers,
                    )
                    incompatible_payload = incompatible_playback.json()
                    if (
                        incompatible_playback.status_code != 200
                        or incompatible_payload.get("ErrorCode") != "NoCompatibleStream"
                        or incompatible_payload.get("MediaSources") != []
                    ):
                        raise RuntimeError(
                            f"unsupported PlaybackInfo profile exposed a source: "
                            f"{route_prefix or '/'} status={incompatible_playback.status_code}"
                        )
                    append_compat_case(
                        f"{prefix}.playback-info-no-compatible-stream", playback_route,
                        {"json": {"UserId": "{user_id}", "DeviceProfile": {},
                                  "EnableDirectPlay": False, "EnableTranscoding": False},
                         "headers": recorded_header,
                         "expected": "incompatible profile receives no media source"},
                        incompatible_playback,
                    )
                    play_session_id = playback_payload["PlaySessionId"]
                    source = playback_payload["MediaSources"][0]
                    stream_url = urlsplit(source["DirectStreamUrl"])
                    query = parse_qs(stream_url.query)
                    ticket = query["api_key"][0]
                    stream_response = client.get(
                        stream_url.path + "?" + stream_url.query,
                        headers={"Range": "bytes=5-15"},
                    )
                    append_compat_case(
                        f"{prefix}.direct-stream-range", f"GET {route_prefix}/Videos/{{item_id}}/stream",
                        {"query": {"api_key": "<ticket>", "PlaySessionId": "{play_session_id}"},
                         "headers": {"Range": "bytes=5-15"}}, stream_response,
                    )
                    local_adapter.unavailable_item_ids.add("item-example-1")
                    unavailable_source_response = client.get(
                        stream_url.path + "?" + stream_url.query,
                        headers={"Range": "bytes=5-15"},
                    )
                    local_adapter.unavailable_item_ids.remove("item-example-1")
                    if unavailable_source_response.status_code != 404:
                        raise RuntimeError(
                            "authorized direct stream did not fail closed when its provider "
                            f"source disappeared: {route_prefix or '/'} "
                            f"{unavailable_source_response.status_code}"
                        )
                    append_compat_case(
                        f"{prefix}.direct-stream-provider-source-unavailable",
                        f"GET {route_prefix}/Videos/{{item_id}}/stream",
                        {"query": {"api_key": "<ticket>", "PlaySessionId": "{play_session_id}"},
                         "headers": {"Range": "bytes=5-15"},
                         "expected": "authorized provider source loss returns 404 without media bytes"},
                        unavailable_source_response,
                    )
                    invalid_ticket_response = client.get(
                        stream_url.path,
                        params={
                            key: ("<invalid-ticket>" if key == "api_key" else values[0])
                            for key, values in query.items()
                        },
                        headers={"Range": "bytes=5-15"},
                    )
                    invalid_ticket_content_type = invalid_ticket_response.headers.get("content-type", "").casefold()
                    invalid_ticket_body = (
                        invalid_ticket_response.json()
                        if invalid_ticket_response.content and "json" in invalid_ticket_content_type
                        else None
                    )
                    if (
                        invalid_ticket_response.status_code != 401
                        or invalid_ticket_content_type.startswith(("video/", "audio/", "image/"))
                        or invalid_ticket_content_type == "application/octet-stream"
                        or not isinstance(invalid_ticket_body, dict)
                        or set(invalid_ticket_body) - {"error", "detail"}
                    ):
                        raise RuntimeError(
                            f"invalid direct-stream ticket without a MediaBrowser token was not denied: "
                            f"{route_prefix or '/'} {invalid_ticket_response.status_code}"
                        )
                    append_compat_case(
                        f"{prefix}.direct-stream-invalid-ticket-denied",
                        f"GET {route_prefix}/Videos/{{item_id}}/stream",
                        {"query": {"api_key": "<invalid-ticket>", "PlaySessionId": "{play_session_id}"},
                         "headers": {"Range": "bytes=5-15"},
                         "expected": "401 authentication error without a media representation"},
                        invalid_ticket_response,
                    )
                    fallback_stream = client.get(
                        stream_url.path,
                        params={
                            key: ("<invalid-ticket>" if key == "api_key" else values[0])
                            for key, values in query.items()
                        },
                        headers={"Range": "bytes=5-15", **request_headers},
                    )
                    append_compat_case(
                        f"{prefix}.direct-stream-invalid-ticket-header-fallback",
                        f"GET {route_prefix}/Videos/{{item_id}}/stream",
                        {"query": {"api_key": "<invalid-ticket>", "PlaySessionId": "{play_session_id}"},
                         "headers": {"Range": "bytes=5-15", **recorded_header},
                         "expected": "invalid ticket falls back to valid MediaBrowser header"},
                        fallback_stream,
                    )
                    if prefix in {"compat", "compat.emby"}:
                        invalid_header_ticket_priority = client.get(
                            stream_url.path + "?" + stream_url.query,
                            headers={
                                "Range": "bytes=5-15",
                                "X-Emby-Token": "<invalid-media-browser-token>",
                                "Authorization": (
                                    'MediaBrowser Client="Ozma", Device="Ozma Controller", '
                                    'DeviceId="ozma-controller", Version="1.0.0", '
                                    'Token="<invalid-media-browser-token>"'
                                ),
                            },
                        )
                        if (
                            invalid_header_ticket_priority.status_code != 206
                            or len(invalid_header_ticket_priority.content) != 11
                        ):
                            raise RuntimeError(
                                "valid direct-stream ticket did not take precedence over invalid "
                                f"header credentials: {route_prefix or '/'} "
                                f"{invalid_header_ticket_priority.status_code}"
                            )
                        append_compat_case(
                            f"{prefix}.direct-stream-valid-ticket-priority",
                            f"GET {route_prefix}/Videos/{{item_id}}/stream",
                            {"query": {"api_key": "<ticket>", "PlaySessionId": "{play_session_id}"},
                             "headers": {
                                 "Range": "bytes=5-15",
                                 "X-Emby-Token": "<invalid-media-browser-token>",
                                 "Authorization": (
                                     'MediaBrowser Client="Ozma", Device="Ozma Controller", '
                                     'DeviceId="ozma-controller", Version="1.0.0", '
                                     'Token="<invalid-media-browser-token>"'
                                 ),
                             },
                             "expected": "valid scoped ticket takes precedence over invalid header credentials"},
                            invalid_header_ticket_priority,
                        )

                        invalid_ticket_header_order = client.get(
                            stream_url.path,
                            params={
                                key: ("<invalid-ticket>" if key == "api_key" else values[0])
                                for key, values in query.items()
                            },
                            headers={
                                "Range": "bytes=5-15",
                                "X-Emby-Token": "<invalid-media-browser-token>",
                                "Authorization": auth_headers["Authorization"],
                            },
                        )
                        invalid_header_content_type = invalid_ticket_header_order.headers.get(
                            "content-type", "",
                        ).casefold()
                        if (
                            invalid_ticket_header_order.status_code != 401
                            or invalid_header_content_type.startswith(("video/", "audio/", "image/"))
                            or invalid_header_content_type == "application/octet-stream"
                        ):
                            raise RuntimeError(
                                "invalid X-Emby-Token did not retain precedence over valid "
                                f"MediaBrowser Authorization: {route_prefix or '/'} "
                                f"{invalid_ticket_header_order.status_code}"
                            )
                        append_compat_case(
                            f"{prefix}.direct-stream-header-source-order",
                            f"GET {route_prefix}/Videos/{{item_id}}/stream",
                            {"query": {"api_key": "<invalid-ticket>", "PlaySessionId": "{play_session_id}"},
                             "headers": {
                                 "Range": "bytes=5-15",
                                 "X-Emby-Token": "<invalid-media-browser-token>",
                                 "Authorization": recorded_authorization_header,
                             },
                             "expected": "first-present X-Emby-Token wins; invalid token denies despite valid Authorization"},
                            invalid_ticket_header_order,
                            principal="media-browser-conflicting-credentials",
                        )
                    event = {"ItemId": movie_id, "PlaySessionId": play_session_id,
                             "PositionTicks": 1_000_000, "IsPaused": False}
                    for event_name, event_path, position in (
                        ("playing", "/Sessions/Playing", 1_000_000),
                        ("progress", "/Sessions/Playing/Progress", 2_000_000),
                    ):
                        event_payload = {**event, "PositionTicks": position}
                        event_response = client.post(f"{route_prefix}{event_path}", json=event_payload, headers=request_headers)
                        append_compat_case(
                            f"{prefix}.session-{event_name}", f"POST {route_prefix}{event_path}",
                            {"json": {"ItemId": "{item_id}", "PlaySessionId": "{play_session_id}",
                                      "PositionTicks": position, "IsPaused": False},
                             "headers": recorded_header}, event_response,
                        )
                    active_sessions = client.get(f"{route_prefix}/Sessions", headers=request_headers)
                    append_compat_case(
                        f"{prefix}.sessions-active", f"GET {route_prefix}/Sessions",
                        {"headers": recorded_header}, active_sessions,
                    )
                    stopped = client.post(
                        f"{route_prefix}/Sessions/Playing/Stopped", json=event, headers=request_headers,
                    )
                    append_compat_case(
                        f"{prefix}.session-stopped", f"POST {route_prefix}/Sessions/Playing/Stopped",
                        {"json": {"ItemId": "{item_id}", "PlaySessionId": "{play_session_id}",
                                  "PositionTicks": 1_000_000, "IsPaused": False},
                         "headers": recorded_header}, stopped,
                    )
                    stopped_sessions = client.get(
                        f"{route_prefix}/Sessions", headers=request_headers,
                    )
                    if stopped_sessions.status_code != 200 or any(
                        row.get("PlaySessionId") == play_session_id
                        for row in stopped_sessions.json()
                    ):
                        raise RuntimeError(
                            f"stopped playback session remained active for {route_prefix or '/'}"
                        )
                    append_compat_case(
                        f"{prefix}.sessions-after-stop", f"GET {route_prefix}/Sessions",
                        {"headers": recorded_header,
                         "expected": "stopped playback session is absent from active-session readback"},
                        stopped_sessions,
                    )
                    hls_path = f"{route_prefix}/Videos/{movie_id}/hls/{play_session_id}/missing/720p/index.m3u8"
                    hls_response = client.get(hls_path, params={"api_key": ticket, "PlaySessionId": play_session_id})
                    append_compat_case(
                        f"{prefix}.hls-missing-session", f"GET {route_prefix}/Videos/{{item_id}}/hls/{{play_session_id}}/{{hls_session_id}}/{{asset_path}}",
                        {"query": {"api_key": "<ticket>", "PlaySessionId": "{play_session_id}"},
                         "expected": "no HLS package exists for the synthetic direct-play session"}, hls_response,
                    )
                hls_transcode_profile = {
                    "TranscodingProfiles": [{
                        "Type": "Video", "Container": "ts", "Protocol": "hls",
                        "VideoCodec": "h264", "AudioCodec": "aac",
                    }],
                }
                hls_login = client.post(
                    "/Users/AuthenticateByName",
                    json={"Username": "fixture-viewer", "Pw": "fixture-password"},
                )
                if hls_login.status_code != 200:
                    raise RuntimeError("could not issue token for compatibility HLS fixture")
                hls_token = hls_login.json()["AccessToken"]
                hls_emby_headers = {"X-Emby-Token": hls_token}
                hls_auth_headers = {"Authorization": jellyfin_authorization_header(hls_token)}
                other_login = client.post(
                    "/Users/AuthenticateByName",
                    json={"Username": "fixture-other-viewer", "Pw": "other-password"},
                )
                if other_login.status_code != 200:
                    raise RuntimeError("could not issue token for HLS cross-principal fixture")
                other_token = other_login.json()["AccessToken"]
                import media_hls as media_hls_module
                from media_hls import HlsPackagingError

                original_package_hls_vod = media_hls_module.package_hls_vod
                hls_failure_routes = (
                    ("compat", "", hls_emby_headers,
                     {"X-Emby-Token": "<media-browser-token>"}),
                    ("compat.authorization", "", hls_auth_headers,
                     {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                    ("compat.emby", "/emby", hls_emby_headers,
                     {"X-Emby-Token": "<media-browser-token>"}),
                    ("compat.emby.authorization", "/emby", hls_auth_headers,
                     {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                )
                hls_entries_before_failure = {path.name for path in hls_root.iterdir()}
                with index._connect() as db:
                    hls_sessions_before_failure = db.execute(
                        "SELECT COUNT(*) FROM media_hls_sessions",
                    ).fetchone()[0]

                def fail_hls_package(*_args, **_kwargs):
                    raise HlsPackagingError("synthetic M0 FFmpeg failure")

                media_hls_module.package_hls_vod = fail_hls_package
                try:
                    for failure_prefix, failure_route_prefix, failure_headers, failure_recorded_header in hls_failure_routes:
                        failure_path = f"{failure_route_prefix}/Items/{hls_movie_id}/PlaybackInfo"
                        failure_response = client.post(
                            failure_path,
                            json={"UserId": viewer.id, "DeviceProfile": hls_transcode_profile,
                                  "EnableDirectPlay": False, "EnableTranscoding": True},
                            headers=failure_headers,
                        )
                        if failure_response.status_code != 503:
                            raise RuntimeError(
                                "HLS packager failure did not produce HTTP 503: "
                                f"{failure_path} returned {failure_response.status_code}"
                            )
                        append_compat_case(
                            f"{failure_prefix}.hls-packaging-failure",
                            f"POST {failure_route_prefix}/Items/{{item_id}}/PlaybackInfo",
                            {"json": {"UserId": "{user_id}", "DeviceProfile": hls_transcode_profile,
                                      "EnableDirectPlay": False, "EnableTranscoding": True},
                             "headers": failure_recorded_header,
                             "expected": "failed HLS packaging returns 503 without publishing a session or media source"},
                            failure_response,
                        )
                        with index._connect() as db:
                            hls_sessions_after_failure = db.execute(
                                "SELECT COUNT(*) FROM media_hls_sessions",
                            ).fetchone()[0]
                        if (
                            hls_sessions_after_failure != hls_sessions_before_failure
                            or {path.name for path in hls_root.iterdir()} != hls_entries_before_failure
                        ):
                            raise RuntimeError(
                                "HLS packaging failure left a reservation or staging entry"
                            )
                finally:
                    media_hls_module.package_hls_vod = original_package_hls_vod

                hls_entries_before_ticket_failures = {path.name for path in hls_root.iterdir()}
                original_issue_ticket = compat.issue_stream_ticket
                with index._connect() as db:
                    hls_sessions_before_ticket_failures = db.execute(
                        "SELECT COUNT(*) FROM media_hls_sessions",
                    ).fetchone()[0]
                ticket_failure_modes = (
                    ("limit", lambda: PlaybackTicketLimitError("synthetic M0 ticket limit"), 429,
                     "Viewer stream ticket limit reached"),
                    ("store", lambda: sqlite3.OperationalError("synthetic M0 ticket-store outage"), 503,
                     "Playback ticket could not be created"),
                )
                for mode, make_error, expected_status, expected_detail in ticket_failure_modes:
                    for failure_prefix, failure_route_prefix, failure_headers, failure_recorded_header in hls_failure_routes:
                        def fail_ticket_creation(*_args, **_kwargs):
                            raise make_error()

                        compat.issue_stream_ticket = fail_ticket_creation
                        try:
                            failure_path = f"{failure_route_prefix}/Items/{hls_movie_id}/PlaybackInfo"
                            ticket_failure_response = client.post(
                                failure_path,
                                json={"UserId": viewer.id, "DeviceProfile": hls_transcode_profile,
                                      "EnableDirectPlay": False, "EnableTranscoding": True},
                                headers=failure_headers,
                            )
                        finally:
                            compat.issue_stream_ticket = original_issue_ticket
                        with index._connect() as db:
                            hls_sessions_after_ticket_failure = db.execute(
                                "SELECT COUNT(*) FROM media_hls_sessions",
                            ).fetchone()[0]
                        if (
                            ticket_failure_response.status_code != expected_status
                            or ticket_failure_response.json().get("detail") != expected_detail
                            or hls_sessions_after_ticket_failure != hls_sessions_before_ticket_failures
                            or {path.name for path in hls_root.iterdir()} != hls_entries_before_ticket_failures
                        ):
                            raise RuntimeError(
                                f"ticket {mode} failure did not clean its HLS reservation/package: "
                                f"{failure_route_prefix or '/'} {ticket_failure_response.status_code}"
                            )
                        append_compat_case(
                            f"{failure_prefix}.hls-ticket-{mode}-failure-cleans-package",
                            f"POST {failure_route_prefix}/Items/{{item_id}}/PlaybackInfo",
                            {"json": {"UserId": "{user_id}", "DeviceProfile": hls_transcode_profile,
                                      "EnableDirectPlay": False, "EnableTranscoding": True},
                             "headers": failure_recorded_header,
                             "expected": f"ticket {mode} failure returns {expected_status} and removes the HLS session/package"},
                            ticket_failure_response,
                        )

                original_create_session = compat.create_playback_session
                original_issue_ticket = compat.issue_stream_ticket
                hls_entries_before_session_limit = {path.name for path in hls_root.iterdir()}
                with index._connect() as db:
                    hls_sessions_before_session_limit = db.execute(
                        "SELECT COUNT(*) FROM media_hls_sessions",
                    ).fetchone()[0]
                for limit_prefix, limit_route_prefix, limit_headers, limit_recorded_header in hls_failure_routes:
                    issued_tickets = []

                    def record_ticket(*args, **kwargs):
                        issued = original_issue_ticket(*args, **kwargs)
                        issued_tickets.append(issued)
                        return issued

                    def fail_playback_session(*_args, **_kwargs):
                        raise PlaybackSessionLimitError("synthetic M0 session limit")

                    compat.issue_stream_ticket = record_ticket
                    compat.create_playback_session = fail_playback_session
                    try:
                        limit_path = f"{limit_route_prefix}/Items/{hls_movie_id}/PlaybackInfo"
                        limit_response = client.post(
                            limit_path,
                            json={"UserId": viewer.id, "DeviceProfile": hls_transcode_profile,
                                  "EnableDirectPlay": False, "EnableTranscoding": True},
                            headers=limit_headers,
                        )
                    finally:
                        compat.issue_stream_ticket = original_issue_ticket
                        compat.create_playback_session = original_create_session
                    with index._connect() as db:
                        hls_sessions_after_session_limit = db.execute(
                            "SELECT COUNT(*) FROM media_hls_sessions",
                        ).fetchone()[0]
                    if (
                        limit_response.status_code != 429
                        or limit_response.headers.get("retry-after") != "60"
                        or len(issued_tickets) != 1
                        or compat.authorize_stream_ticket(issued_tickets[0], hls_movie_id) is not None
                        or hls_sessions_after_session_limit != hls_sessions_before_session_limit
                        or {path.name for path in hls_root.iterdir()} != hls_entries_before_session_limit
                    ):
                        raise RuntimeError(
                            "playback-session limit did not revoke its unpublished ticket and HLS package: "
                            f"{limit_route_prefix or '/'} {limit_response.status_code}"
                        )
                    append_compat_case(
                        f"{limit_prefix}.playback-session-limit-rolls-back-hls",
                        f"POST {limit_route_prefix}/Items/{{item_id}}/PlaybackInfo",
                        {"json": {"UserId": "{user_id}", "DeviceProfile": hls_transcode_profile,
                                  "EnableDirectPlay": False, "EnableTranscoding": True},
                         "headers": limit_recorded_header,
                         "expected": "session-limit rejection revokes the unpublished ticket and removes its HLS session/package"},
                        limit_response,
                    )

                hls_entries_before_store_failure = {path.name for path in hls_root.iterdir()}
                with index._connect() as db:
                    hls_sessions_before_store_failure = db.execute(
                        "SELECT COUNT(*) FROM media_hls_sessions",
                    ).fetchone()[0]
                for failure_prefix, failure_route_prefix, failure_headers, failure_recorded_header in hls_failure_routes:
                    issued_tickets = []

                    def record_failure_ticket(*args, **kwargs):
                        issued = original_issue_ticket(*args, **kwargs)
                        issued_tickets.append(issued)
                        return issued

                    def fail_playback_session_store(*_args, **_kwargs):
                        raise sqlite3.OperationalError("synthetic M0 session-store outage")

                    compat.issue_stream_ticket = record_failure_ticket
                    compat.create_playback_session = fail_playback_session_store
                    try:
                        failure_path = f"{failure_route_prefix}/Items/{hls_movie_id}/PlaybackInfo"
                        store_failure_response = client.post(
                            failure_path,
                            json={"UserId": viewer.id, "DeviceProfile": hls_transcode_profile,
                                  "EnableDirectPlay": False, "EnableTranscoding": True},
                            headers=failure_headers,
                        )
                    finally:
                        compat.issue_stream_ticket = original_issue_ticket
                        compat.create_playback_session = original_create_session
                    with index._connect() as db:
                        hls_sessions_after_store_failure = db.execute(
                            "SELECT COUNT(*) FROM media_hls_sessions",
                        ).fetchone()[0]
                    if (
                        store_failure_response.status_code != 503
                        or store_failure_response.json().get("detail")
                        != "Playback session could not be created"
                        or len(issued_tickets) != 1
                        or compat.authorize_stream_ticket(issued_tickets[0], hls_movie_id) is not None
                        or hls_sessions_after_store_failure != hls_sessions_before_store_failure
                        or {path.name for path in hls_root.iterdir()} != hls_entries_before_store_failure
                    ):
                        raise RuntimeError(
                            "session-store failure did not revoke its unpublished ticket and HLS package: "
                            f"{failure_route_prefix or '/'} {store_failure_response.status_code}"
                        )
                    append_compat_case(
                        f"{failure_prefix}.playback-session-store-failure-rolls-back-hls",
                        f"POST {failure_route_prefix}/Items/{{item_id}}/PlaybackInfo",
                        {"json": {"UserId": "{user_id}", "DeviceProfile": hls_transcode_profile,
                                  "EnableDirectPlay": False, "EnableTranscoding": True},
                         "headers": failure_recorded_header,
                         "expected": "session-store failure returns 503 and removes the unpublished ticket, HLS session and package"},
                        store_failure_response,
                    )

                for prefix, route_prefix, request_headers, recorded_header in (
                    ("compat", "", hls_emby_headers, {"X-Emby-Token": "<media-browser-token>"}),
                    ("compat.authorization", "", hls_auth_headers,
                     {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                    ("compat.emby", "/emby", hls_emby_headers, {"X-Emby-Token": "<media-browser-token>"}),
                    ("compat.emby.authorization", "/emby", hls_auth_headers,
                     {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}),
                ):
                    hls_playback_path = f"{route_prefix}/Items/{hls_movie_id}/PlaybackInfo"
                    hls_playback_route = f"POST {route_prefix}/Items/{{item_id}}/PlaybackInfo"
                    hls_playback = client.post(
                        hls_playback_path,
                        json={"UserId": viewer.id, "DeviceProfile": hls_transcode_profile,
                              "EnableDirectPlay": False, "EnableTranscoding": True},
                        headers=request_headers,
                    )
                    if hls_playback.status_code != 200:
                        raise RuntimeError(
                            f"synthetic compatibility HLS PlaybackInfo failed: "
                            f"{route_prefix or '/'} {hls_playback.status_code} {hls_playback.text[:200]}"
                        )
                    hls_payload = hls_playback.json()
                    hls_session_play_id = hls_payload["PlaySessionId"]
                    hls_source = hls_payload["MediaSources"][0]
                    hls_master_url = urlsplit(hls_source["DirectStreamUrl"])
                    hls_query = parse_qs(hls_master_url.query)
                    hls_ticket = hls_query["api_key"][0]
                    hls_master_path = route_prefix + hls_master_url.path
                    hls_request_query = {
                        key: values[0] for key, values in hls_query.items()
                    }
                    append_compat_case(
                        f"{prefix}.hls-playback-info", hls_playback_route,
                        {"json": {"UserId": "{user_id}", "DeviceProfile": hls_transcode_profile,
                                  "EnableDirectPlay": False, "EnableTranscoding": True},
                         "headers": recorded_header}, hls_playback,
                    )
                    valid_session_event = {
                        "ItemId": hls_movie_id,
                        "PlaySessionId": hls_session_play_id,
                        "PositionTicks": 0,
                        "IsPaused": False,
                    }
                    session_event_vectors = (
                        ("missing-identifiers", {"PositionTicks": 0}, 422),
                        ("item-id-wrong-type", {**valid_session_event, "ItemId": 123}, 422),
                        ("session-id-wrong-type", {**valid_session_event, "PlaySessionId": 123}, 422),
                        ("negative-position", {**valid_session_event, "PositionTicks": -1}, 422),
                        ("fractional-position", {**valid_session_event, "PositionTicks": 1.5}, 422),
                        ("paused-wrong-type", {**valid_session_event, "IsPaused": "false"}, 422),
                        ("unknown-item-id", {**valid_session_event, "ItemId": "not-a-session-item"}, 404),
                        ("unknown-session-id", {**valid_session_event, "PlaySessionId": "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee"}, 404),
                    )
                    for event_suffix, event_label in (
                        ("Playing", "playing"),
                        ("Playing/Progress", "progress"),
                        ("Playing/Stopped", "stopped"),
                    ):
                        event_path = f"{route_prefix}/Sessions/{event_suffix}"
                        event_route = f"POST {event_path}"
                        for value_class, event_body, expected_status in session_event_vectors:
                            malformed_event = client.post(
                                event_path, json=event_body, headers=request_headers,
                            )
                            if malformed_event.status_code != expected_status:
                                raise RuntimeError(
                                    f"session {event_label} body class {value_class} "
                                    f"returned {malformed_event.status_code}, expected {expected_status}"
                                )
                            recorded_event_body = {
                                key: (
                                    "{item_id}" if key == "ItemId" and value == hls_movie_id
                                    else "{play_session_id}" if key == "PlaySessionId" and value == hls_session_play_id
                                    else value
                                )
                                for key, value in event_body.items()
                            }
                            append_compat_case(
                                f"{prefix}.session-event-{event_label}-{value_class}",
                                event_route,
                                {"json": recorded_event_body, "headers": recorded_header,
                                 "expected": f"{expected_status} with no playback-session mutation or media bytes"},
                                malformed_event,
                            )
                    invalid_hls_ticket = client.get(
                        hls_master_path,
                        params={**hls_request_query, "api_key": "invalid-ticket"},
                        headers=request_headers,
                    )
                    append_compat_case(
                        f"{prefix}.hls-invalid-ticket-denied",
                        f"GET {route_prefix}/Videos/{{item_id}}/hls/{{play_session_id}}/{{hls_session_id}}/{{asset_path}}",
                        {"query": {"api_key": "<invalid-ticket>", "PlaySessionId": "{play_session_id}"},
                         "headers": recorded_header,
                         "expected": "valid MediaBrowser token cannot replace the scoped HLS playback ticket"},
                        invalid_hls_ticket,
                    )
                    hls_master = client.get(
                        hls_master_path, params=hls_request_query,
                    )
                    if hls_master.status_code != 200 or "#EXTM3U" not in hls_master.text:
                        raise RuntimeError(
                            f"authorized compatibility HLS master failed: "
                            f"{route_prefix or '/'} status={hls_master.status_code}"
                        )
                    append_compat_hls_case(
                        f"{prefix}.hls-master-authorized",
                        f"GET {route_prefix}/Videos/{{item_id}}/hls/{{play_session_id}}/{{hls_session_id}}/{{asset_path}}",
                        {"query": {"api_key": "<ticket>", "PlaySessionId": "{play_session_id}"},
                         "expected": "scoped HLS ticket authorizes the asset without a MediaBrowser header"}, hls_master,
                    )
                    other_viewer_hls = client.get(
                        hls_master_path,
                        params={**hls_request_query, "api_key": "invalid-ticket"},
                        headers={"X-Emby-Token": other_token},
                    )
                    append_compat_case(
                        f"{prefix}.hls-invalid-ticket-other-viewer-denied",
                        f"GET {route_prefix}/Videos/{{item_id}}/hls/{{play_session_id}}/{{hls_session_id}}/{{asset_path}}",
                        {"query": {"api_key": "<invalid-ticket>", "PlaySessionId": "{play_session_id}"},
                         "headers": {"X-Emby-Token": "<other-viewer-token>"},
                         "expected": "an unrelated MediaBrowser token cannot replace the scoped HLS ticket"},
                        other_viewer_hls, principal="media-browser-viewer-cross-principal",
                    )
                    if other_viewer_hls.status_code != 401:
                        raise RuntimeError("invalid compatibility HLS ticket was accepted with another viewer token")
                    variant_ref = next(
                        line.strip() for line in hls_master.text.splitlines()
                        if line.strip() and not line.startswith("#")
                    )
                    variant_url = urlsplit(variant_ref)
                    variant_path = route_prefix + variant_url.path
                    variant_query = parse_qs(variant_url.query)
                    variant_response = client.get(
                        variant_path,
                        params={key: values[0] for key, values in variant_query.items()},
                    )
                    if variant_response.status_code != 200:
                        raise RuntimeError(
                            f"authorized compatibility HLS variant failed: "
                            f"{route_prefix or '/'} status={variant_response.status_code}"
                        )
                    append_compat_hls_case(
                        f"{prefix}.hls-variant-authorized",
                        f"GET {route_prefix}/Videos/{{item_id}}/hls/{{play_session_id}}/{{hls_session_id}}/{{asset_path}}",
                        {"query": {"api_key": "<ticket>", "PlaySessionId": "{play_session_id}"},
                         "headers": recorded_header}, variant_response,
                    )
                    segment_ref = next(
                        line.strip() for line in variant_response.text.splitlines()
                        if line.strip() and not line.startswith("#")
                    )
                    segment_url = urlsplit(segment_ref)
                    segment_path = route_prefix + segment_url.path
                    segment_query = parse_qs(segment_url.query)
                    segment_response = client.get(
                        segment_path,
                        params={key: values[0] for key, values in segment_query.items()},
                    )
                    if segment_response.status_code != 200 or not segment_response.content:
                        raise RuntimeError(
                            f"authorized compatibility HLS segment failed: "
                            f"{route_prefix or '/'} status={segment_response.status_code}"
                        )
                    append_compat_case(
                        f"{prefix}.hls-segment-authorized",
                        f"GET {route_prefix}/Videos/{{item_id}}/hls/{{play_session_id}}/{{hls_session_id}}/{{asset_path}}",
                        {"query": {"api_key": "<ticket>", "PlaySessionId": "{play_session_id}"},
                         "headers": recorded_header}, segment_response,
                    )
                    hls_asset_base = hls_master_path.rsplit("/", 1)[0]
                    for attack_name, attack_asset in (
                        ("encoded-parent", "%2e%2e%2fmaster.m3u8"),
                        ("encoded-nested-parent", "720p%2f..%2f..%2fmaster.m3u8"),
                        ("double-encoded-parent", "%252e%252e%252fmaster.m3u8"),
                        ("unlisted-asset", "unlisted.txt"),
                    ):
                        unsafe_asset = client.get(
                            f"{hls_asset_base}/{attack_asset}",
                            params=hls_request_query,
                        )
                        if unsafe_asset.status_code not in {401, 404} or unsafe_asset.headers.get(
                            "content-type", ""
                        ).casefold().startswith(("video/", "audio/", "application/vnd.apple.mpegurl")):
                            raise RuntimeError(
                                f"scoped HLS ticket exposed unsafe asset path {attack_name}: "
                                f"{route_prefix or '/'} status={unsafe_asset.status_code}"
                            )
                        append_compat_case(
                            f"{prefix}.hls-unsafe-asset-{attack_name}",
                            f"GET {route_prefix}/Videos/{{item_id}}/hls/{{play_session_id}}/{{hls_session_id}}/{{asset_path}}",
                            {"path": {"asset_path": attack_asset},
                             "query": {"api_key": "<ticket>", "PlaySessionId": "{play_session_id}"},
                             "expected": "malformed path is denied before file access, including when a valid ticket is supplied"},
                            unsafe_asset,
                        )
                    missing_authorized_asset = client.get(
                        f"{hls_asset_base}/9999p/index.m3u8",
                        params=hls_request_query,
                    )
                    if missing_authorized_asset.status_code != 404:
                        raise RuntimeError(
                            f"authorized missing HLS asset returned "
                            f"{missing_authorized_asset.status_code}"
                        )
                    append_compat_case(
                        f"{prefix}.hls-authorized-missing-asset",
                        f"GET {route_prefix}/Videos/{{item_id}}/hls/{{play_session_id}}/{{hls_session_id}}/{{asset_path}}",
                        {"path": {"asset_path": "9999p/index.m3u8"},
                         "query": {"api_key": "<ticket>", "PlaySessionId": "{play_session_id}"},
                         "expected": "valid ticket for a nonexistent whitelisted path returns 404"},
                        missing_authorized_asset,
                    )
                    hls_session_id = hls_master_path.rsplit("/", 2)[1]
                    package_root = hls_root / hls_session_id
                    relative_segment = "/".join(segment_url.path.rsplit("/hls/", 1)[1].split("/")[2:])
                    segment_target = package_root.joinpath(*relative_segment.split("/"))
                    original_segment = segment_target.with_name(segment_target.name + ".m0-original")
                    outside_asset = tmp / f"outside-hls-{prefix.replace('.', '-')}.bin"
                    outside_asset.write_bytes(b"outside package sentinel")
                    if original_segment.exists() or segment_target.is_symlink() or not segment_target.is_file():
                        raise RuntimeError("HLS symlink fixture did not find its expected segment")
                    try:
                        segment_target.replace(original_segment)
                        os.symlink(outside_asset, segment_target)
                        symlink_asset = client.get(
                            segment_path,
                            params={key: values[0] for key, values in variant_query.items()},
                        )
                        if symlink_asset.status_code != 404 or b"outside package sentinel" in symlink_asset.content:
                            raise RuntimeError(
                                f"authorized HLS symlink escaped its package: "
                                f"{route_prefix or '/'} status={symlink_asset.status_code}"
                            )
                        append_compat_case(
                            f"{prefix}.hls-symlinked-segment-denied",
                            f"GET {route_prefix}/Videos/{{item_id}}/hls/{{play_session_id}}/{{hls_session_id}}/{{asset_path}}",
                            {"path": {"asset_path": relative_segment},
                             "query": {"api_key": "<ticket>", "PlaySessionId": "{play_session_id}"},
                             "expected": "valid scoped ticket cannot follow a package segment symlink outside its root"},
                            symlink_asset,
                        )
                    finally:
                        if segment_target.is_symlink():
                            segment_target.unlink()
                        if original_segment.exists():
                            original_segment.replace(segment_target)
                        outside_asset.unlink(missing_ok=True)
                    restored_segment = client.get(
                        segment_path,
                        params={key: values[0] for key, values in variant_query.items()},
                    )
                    if (
                        restored_segment.status_code != 200
                        or restored_segment.content != segment_response.content
                    ):
                        raise RuntimeError(
                            f"authorized HLS segment did not survive symlink-probe restoration: "
                            f"{route_prefix or '/'} status={restored_segment.status_code}"
                        )
                    append_compat_case(
                        f"{prefix}.hls-segment-restored-after-symlink-probe",
                        f"GET {route_prefix}/Videos/{{item_id}}/hls/{{play_session_id}}/{{hls_session_id}}/{{asset_path}}",
                        {"path": {"asset_path": relative_segment},
                         "query": {"api_key": "<ticket>", "PlaySessionId": "{play_session_id}"},
                         "expected": "restoring the original authorized segment preserves the exact media bytes"},
                        restored_segment,
                    )
                    original_package = package_root.with_name(hls_session_id + ".m0-original")
                    outside_package = tmp / f"outside-hls-package-{prefix.replace('.', '-')}"
                    (outside_package / "720p").mkdir(parents=True, mode=0o700)
                    (outside_package / "720p" / "segment_00000.ts").write_bytes(
                        b"outside package root sentinel",
                    )
                    try:
                        package_root.replace(original_package)
                        os.symlink(outside_package, package_root, target_is_directory=True)
                        escaped_package = client.get(
                            segment_path,
                            params={key: values[0] for key, values in variant_query.items()},
                        )
                        if escaped_package.status_code != 404 or b"outside package root sentinel" in escaped_package.content:
                            raise RuntimeError(
                                f"authorized HLS request followed an outside package symlink: "
                                f"{route_prefix or '/'} status={escaped_package.status_code}"
                            )
                        append_compat_case(
                            f"{prefix}.hls-package-symlink-denied",
                            f"GET {route_prefix}/Videos/{{item_id}}/hls/{{play_session_id}}/{{hls_session_id}}/{{asset_path}}",
                            {"path": {"asset_path": relative_segment},
                             "query": {"api_key": "<ticket>", "PlaySessionId": "{play_session_id}"},
                             "expected": "valid scoped ticket cannot follow a package-root symlink outside the configured HLS root"},
                            escaped_package,
                        )
                    finally:
                        if package_root.is_symlink():
                            package_root.unlink()
                        if original_package.exists():
                            original_package.replace(package_root)
                        shutil.rmtree(outside_package, ignore_errors=True)
                    restored_package_segment = client.get(
                        segment_path,
                        params={key: values[0] for key, values in variant_query.items()},
                    )
                    if (
                        restored_package_segment.status_code != 200
                        or restored_package_segment.content != segment_response.content
                    ):
                        raise RuntimeError(
                            f"authorized HLS package did not survive root-symlink probe: "
                            f"{route_prefix or '/'} status={restored_package_segment.status_code}"
                        )
                    append_compat_case(
                        f"{prefix}.hls-package-restored-after-symlink-probe",
                        f"GET {route_prefix}/Videos/{{item_id}}/hls/{{play_session_id}}/{{hls_session_id}}/{{asset_path}}",
                        {"path": {"asset_path": relative_segment},
                         "query": {"api_key": "<ticket>", "PlaySessionId": "{play_session_id}"},
                         "expected": "restoring the real package directory preserves its authorized segment bytes"},
                        restored_package_segment,
                    )
                    stopped_hls = client.post(
                        f"{route_prefix}/Sessions/Playing/Stopped",
                        json={"ItemId": hls_movie_id, "PlaySessionId": hls_session_play_id,
                              "PositionTicks": 0, "IsPaused": False},
                        headers=request_headers,
                    )
                    append_compat_case(
                        f"{prefix}.hls-session-stopped",
                        f"POST {route_prefix}/Sessions/Playing/Stopped",
                        {"json": {"ItemId": "{item_id}", "PlaySessionId": "{play_session_id}",
                                  "PositionTicks": 0, "IsPaused": False},
                         "headers": recorded_header}, stopped_hls,
                    )
                    if stopped_hls.status_code != 204:
                        raise RuntimeError("compatibility HLS playback session did not stop")
                    stopped_hls_asset = client.get(
                        hls_master_path, params=hls_request_query,
                    )
                    append_compat_case(
                        f"{prefix}.hls-denied-after-stop",
                        f"GET {route_prefix}/Videos/{{item_id}}/hls/{{play_session_id}}/{{hls_session_id}}/{{asset_path}}",
                        {"query": {"api_key": "<ticket>", "PlaySessionId": "{play_session_id}"},
                         "headers": recorded_header,
                         "expected": "stopped playback session cannot serve its HLS package"},
                        stopped_hls_asset,
                    )
                    if stopped_hls_asset.status_code != 404:
                        raise RuntimeError("stopped compatibility HLS session remained accessible")

                for logout_id, logout_path, header_kind in (
                    ("canonical-x-emby", "/Sessions/Logout", "x-emby"),
                    ("canonical-authorization", "/Sessions/Logout", "authorization"),
                    ("emby-x-emby", "/emby/Sessions/Logout", "x-emby"),
                    ("emby-authorization", "/emby/Sessions/Logout", "authorization"),
                ):
                    logout_login = client.post(
                        "/Users/AuthenticateByName",
                        json={"Username": "fixture-viewer", "Pw": "fixture-password"},
                    )
                    if logout_login.status_code != 200:
                        raise RuntimeError("could not issue token for logout revocation fixture")
                    logout_token = logout_login.json()["AccessToken"]
                    if header_kind == "x-emby":
                        logout_headers = {"X-Emby-Token": logout_token}
                        recorded_headers = {"X-Emby-Token": "<media-browser-token>"}
                    else:
                        logout_headers = {"Authorization": jellyfin_authorization_header(logout_token)}
                        recorded_headers = {"Authorization": "MediaBrowser Client=\"Ozma\", Device=\"Ozma Controller\", DeviceId=\"ozma-controller\", Version=\"1.0.0\", Token=\"<media-browser-token>\""}
                    logout_response = client.post(logout_path, headers=logout_headers)
                    readback = client.get("/System/Info", headers=logout_headers)
                    if logout_response.status_code != 204 or readback.status_code != 401:
                        raise RuntimeError(
                            f"logout did not revoke its token for {logout_path} via {header_kind}: "
                            f"logout={logout_response.status_code}, readback={readback.status_code}"
                        )
                    cases.append({
                        "id": f"compat.logout-revokes-token-{logout_id}",
                        "route": f"POST {logout_path}",
                        "principal": "media-browser-viewer",
                        "request": {"headers": recorded_headers,
                                    "expected": "logout revokes the supplied token"},
                        "response": {"status": logout_response.status_code,
                                     "readback_route": "GET /System/Info",
                                     "readback_status": readback.status_code},
                    })
                logout = client.post("/Sessions/Logout", headers=emby_headers)
                cases.append({
                    "id": "compat.logout", "route": "POST /Sessions/Logout",
                    "principal": "media-browser-viewer", "request": {},
                    "response": {"status": logout.status_code},
                })
                alias_login = client.post(
                    "/emby/Users/authenticatebyname",
                    json={"Username": "fixture-viewer", "Pw": "fixture-password"},
                )
                alias_login_response = {key: value for key, value in alias_login.json().items() if key != "AccessToken"}
                cases.append({
                    "id": "compat.emby-login-lowercase", "route": "POST /emby/Users/authenticatebyname",
                    "principal": "anonymous", "request": {"json": login_body},
                    "response": {"status": alias_login.status_code, "json": _scrub(alias_login_response)},
                })
                alias_logout = client.post(
                    "/emby/Sessions/Logout",
                    headers={"X-Emby-Token": alias_login.json().get("AccessToken", "")},
                )
                append_compat_case(
                    "compat.emby-logout", "POST /emby/Sessions/Logout", {}, alias_logout,
                )
            if old_artwork_root is None:
                os.environ.pop("OZMA_MEDIA_ARTWORK_ROOT", None)
            else:
                os.environ["OZMA_MEDIA_ARTWORK_ROOT"] = old_artwork_root
            _capture_json_key_order(cases)
            catalog_result = {"fixture_set": "catalog-scoped-read", "cases": cases}
            # Reopen the compatibility database after dropping the runtime
            # object. Capture only boolean outcomes and the non-secret server
            # identity; never serialize the opaque token.
            token, _ = compat.authenticate("fixture-viewer", "fixture-password")
            server_id = compat.server_id
            compat_db = compat.database_path
            del compat
            reopened_compat = JellyfinCompatibilityRuntime(
                user_manager=users, database_path=compat_db,
            )
            active_token_survived = reopened_compat.authorize(token) is not None
            server_id_survived = reopened_compat.server_id == server_id
            revoked = reopened_compat.revoke(token)
            del reopened_compat
            revoked_compat = JellyfinCompatibilityRuntime(
                user_manager=users, database_path=compat_db,
            )
            catalog_result["compatibility_store_reopen"] = {
                "active_token_survived_reopen": active_token_survived,
                "server_id_survived_reopen": server_id_survived,
                "revocation_persisted_after_reopen": (
                    revoked and revoked_compat.authorize(token) is None
                ),
                "database_mode_private": (compat_db.stat().st_mode & 0o777) == 0o600,
                "token_serialized": False,
                "owner_handoff_qualified": False,
            }
            if not all((active_token_survived, server_id_survived,
                        catalog_result["compatibility_store_reopen"]["revocation_persisted_after_reopen"],
                        catalog_result["compatibility_store_reopen"]["database_mode_private"])):
                raise RuntimeError("Jellyfin compatibility state did not survive runtime reopen.")
            return catalog_result
        finally:
            Seerr.find = original_seerr_find
            for key in tuple(os.environ):
                if key.startswith(ISOLATED_ENV_PREFIXES):
                    os.environ.pop(key, None)
            os.environ.update(original_media_env)
            os.chdir(previous)


def capture_decisions() -> dict:
    sys.path[:0] = [str(REPO), str(CONTROLLER)]
    from controller.media_router import (
        KodiCommandOutcomeUnknown, KodiRpcError, MediaItem, MediaRouter,
        MediaRouterConfig, MediaRouterError,
    )

    async def run() -> dict:
        cases = []

        # Duplicate exact candidates are an ambiguity decision; no receiver
        # command is allowed for this case.
        router = MediaRouter(MediaRouterConfig(kodi_url="http://kodi.invalid", kodi_user="fixture", kodi_password="fixture"))
        opened = []

        async def duplicate_search(_query, kind="auto", limit=10):
            return [
                MediaItem("edition-a", "Solaris", 1972, "movie", "kodi"),
                MediaItem("edition-b", "Solaris", 1972, "movie", "kodi"),
            ], []

        async def open_item(item):
            opened.append(item.id)
            return False

        router.search_with_status = duplicate_search
        router._play_kodi_item = open_item
        decision = await router.play("Solaris", kind="movie")
        cases.append({"id": "playback.duplicate-edition-ambiguous", "result": decision, "receiver_open_calls": opened})

        # One failed provider plus an empty healthy provider must remain
        # incomplete, rather than becoming a definitive no-match.
        router = MediaRouter(MediaRouterConfig(
            kodi_url="http://kodi.invalid", kodi_user="fixture", kodi_password="fixture",
            jellyfin_url="http://jellyfin.invalid", jellyfin_api_key="fixture", jellyfin_user_id="fixture-viewer",
        ))

        async def failed_jellyfin(*_args, **_kwargs):
            raise MediaRouterError("synthetic provider transport failure")

        async def empty_kodi(method, _params=None):
            if method != "VideoLibrary.GetMovies":
                raise AssertionError(f"unexpected receiver method {method}")
            return {"movies": []}

        router.search_jellyfin = failed_jellyfin
        router._kodi = empty_kodi
        incomplete = await router.play("Unknown Film", kind="movie")
        cases.append({"id": "provider.failure-not-no-match", "result": incomplete})

        # Receiver readback confirms the exact provider item and media type.
        router = MediaRouter(MediaRouterConfig(kodi_url="http://kodi.invalid", kodi_user="fixture", kodi_password="fixture"))
        async def matching_readback(method, params=None):
            if method == "Player.GetActivePlayers":
                return [{"playerid": 1, "type": "video"}]
            if method == "Player.GetItem":
                return {"item": {"id": 23, "type": "movie", "label": "Solaris"}}
            raise AssertionError(f"unexpected receiver method {method}")
        router._kodi = matching_readback
        confirmed = await router._wait_for_playback(MediaItem("23", "Solaris", 1972, "movie", "kodi"), timeout=0.1)
        cases.append({"id": "receiver.matching-readback", "result": confirmed})

        # A different active item must not be promoted to successful playback.
        async def mismatched_readback(method, params=None):
            if method == "Player.GetActivePlayers":
                return [{"playerid": 1, "type": "video"}]
            if method == "Player.GetItem":
                return {"item": {"id": 99, "type": "movie", "label": "Different Movie"}}
            raise AssertionError(f"unexpected receiver method {method}")
        router._kodi = mismatched_readback
        try:
            await router._wait_for_playback(MediaItem("23", "Solaris", 1972, "movie", "kodi"), timeout=0.001)
            mismatch = {"status": "unexpected-success"}
        except KodiCommandOutcomeUnknown as exc:
            mismatch = {"status": "unknown", "error": str(exc)}
        cases.append({"id": "receiver.mismatched-readback", "result": mismatch})

        # Receiver accepted/unknown is modeled at the actual open seam. The
        # production adapter must issue exactly one Player.Open and preserve
        # the unknown result when its reply is lost.
        router = MediaRouter(MediaRouterConfig(kodi_url="http://kodi.invalid", kodi_user="fixture", kodi_password="fixture"))
        calls = []

        async def no_op(*_args, **_kwargs):
            return None

        async def lost_open(method, params=None):
            calls.append({"method": method, "params": params or {}})
            if method == "VideoLibrary.GetMovieDetails":
                return {"moviedetails": {"resume": {"position": 12.0}}}
            if method == "Player.Open":
                raise KodiCommandOutcomeUnknown("Kodi may have started playback, but its reply was lost. Check the player before retrying.")
            if method == "Player.GetActivePlayers":
                return []
            raise AssertionError(f"unexpected receiver method {method}")

        router._ensure_tv_on = no_op
        router._stop_playback = no_op
        router._ensure_kodi_ready = no_op
        router._kodi = lost_open
        production_wait = router._wait_for_playback

        async def short_lost_open_readback(expected):
            return await production_wait(expected, timeout=0.01)

        router._wait_for_playback = short_lost_open_readback
        try:
            await router._play_kodi_item(MediaItem("42", "Solaris", 1972, "movie", "kodi"))
            outcome = {"status": "unexpected-success"}
        except KodiCommandOutcomeUnknown as exc:
            outcome = {"status": "unknown", "error": str(exc)}
        cases.append({"id": "receiver.lost-open-reply", "result": outcome, "rpc_calls": calls})

        # Even when Player.Open returns successfully, absent player readback is
        # not proof of playback. The accepted command must not be retried.
        router = MediaRouter(MediaRouterConfig(kodi_url="http://kodi.invalid", kodi_user="fixture", kodi_password="fixture"))
        calls = []
        async def open_without_readback(method, params=None):
            calls.append(method)
            if method == "VideoLibrary.GetMovieDetails":
                return {"moviedetails": {"resume": {"position": 0.0}}}
            if method == "Player.Open":
                return {"accepted": True}
            if method == "Player.GetActivePlayers":
                return []
            raise AssertionError(f"unexpected receiver method {method}")

        original_wait = router._wait_for_playback

        async def short_readback_wait(expected, timeout=5.0):
            return await original_wait(expected, timeout=0.001)

        router._ensure_tv_on = no_op
        router._stop_playback = no_op
        router._ensure_kodi_ready = no_op
        router._kodi = open_without_readback
        router._wait_for_playback = short_readback_wait
        try:
            await router._play_kodi_item(MediaItem("43", "Solaris", 1972, "movie", "kodi"))
            no_readback = {"status": "unexpected-success"}
        except KodiCommandOutcomeUnknown as exc:
            no_readback = {"status": "unknown", "error": str(exc)}
        cases.append({
            "id": "receiver.accepted-open-no-readback",
            "result": no_readback,
            "player_open_calls": calls.count("Player.Open"),
            "rpc_methods": calls,
        })

        # A definite JSON-RPC rejection of the resume option permits exactly
        # one compatibility retry without that option; playback still needs
        # exact-item receiver readback before it is confirmed.
        router = MediaRouter(MediaRouterConfig(kodi_url="http://kodi.invalid", kodi_user="fixture", kodi_password="fixture"))
        calls = []

        async def resume_option_fallback(method, params=None):
            if method == "VideoLibrary.GetMovieDetails":
                return {"moviedetails": {"resume": {"position": 12.0}}}
            if method == "Player.Open":
                calls.append(params or {})
                if "options" in (params or {}):
                    raise KodiRpcError("resume option is unsupported", code=-32602)
                return {}
            if method == "Player.GetActivePlayers":
                return [{"playerid": 1, "type": "video"}]
            if method == "Player.GetItem":
                return {"item": {"id": 44, "type": "movie", "label": "Solaris"}}
            raise AssertionError(f"unexpected receiver method {method}")

        router._ensure_tv_on = no_op
        router._stop_playback = no_op
        router._ensure_kodi_ready = no_op
        router._kodi = resume_option_fallback
        fallback_item = MediaItem("44", "Solaris", 1972, "movie", "kodi")
        resumed = await router._play_kodi_item(fallback_item)
        cases.append({
            "id": "receiver.resume-option-rejected-fallback",
            "result": {
                "status": "confirmed",
                "resumed": resumed,
                "playback_evidence": fallback_item.playback_evidence,
            },
            "player_open_params": calls,
        })
        return {"fixture_set": "playback-provider-recovery-receiver", "cases": cases}

    return asyncio.run(run())


def capture_request_recovery() -> dict:
    sys.path[:0] = [str(REPO), str(CONTROLLER)]
    from controller.voice_seerr import Movie, Seerr, SeerrError, SeerrRequestRejected

    async def run():
        cases = []

        async def capture_case(case_id, readback, post_error, expected_readback):
            seerr = Seerr("http://127.0.0.1:5055", "fixture", 7)
            calls = {"post_calls": 0, "status_read_calls": 0}

            async def status(_movie):
                calls["status_read_calls"] += 1
                if calls["status_read_calls"] == 1:
                    return None, False
                if readback == "requested":
                    seerr.last_request_id = "request-42"
                    return 2, True
                if readback == "unavailable":
                    raise SeerrError("I couldn't read Seerr right now.")
                return None, False

            async def call(method, path, **kwargs):
                if method == "POST" and path == "/request":
                    calls["post_calls"] += 1
                    raise post_error
                raise AssertionError(f"unexpected provider call {method} {path}")

            seerr.status = status
            seerr.call = call
            try:
                message = await seerr.request(Movie(123, "Example Movie", "2020"))
                result = {"status": "requested", "message": message}
            except SeerrRequestRejected as exc:
                result = {"status": "rejected", "message": str(exc)}
            except SeerrError as exc:
                result = {"status": "unknown", "message": str(exc)}
            result.update({"request_id": seerr.last_request_id, **calls})
            case = {
                "id": case_id,
                "method": "media.seerr.request",
                "input": {
                    "movie": {"tmdb_id": 123, "title": "Example Movie", "year": "2020"},
                    "post_reply": "lost" if not isinstance(post_error, SeerrRequestRejected) else "http_400",
                    "status_readback": expected_readback,
                },
                "rpc_request": {
                    "movie": {"id": 123, "title": "Example Movie", "year": "2020"},
                    "idempotency_key": "fixture-work-tmdb-123",
                },
                "result": result,
            }
            if result["status"] == "requested":
                case["rpc_response"] = {
                    "outcome": "now_exists",
                    "message": result["message"],
                    "request_id": result["request_id"],
                }
            else:
                case["rpc_fault"] = "rejected" if result["status"] == "rejected" else "outcome_unknown"
            cases.append(case)

        await capture_case(
            "recovery.lost-post-reconciled",
            "requested",
            SeerrError("I couldn't confirm that Seerr accepted the request. Check Seerr before retrying."),
            "requested",
        )
        await capture_case(
            "recovery.lost-post-remains-unknown",
            "absent",
            SeerrError("I couldn't confirm that Seerr accepted the request. Check Seerr before retrying."),
            "absent",
        )
        await capture_case(
            "recovery.lost-post-status-unavailable",
            "unavailable",
            SeerrError("I couldn't confirm that Seerr accepted the request. Check Seerr before retrying."),
            "provider_error",
        )
        await capture_case(
            "recovery.definite-request-rejection",
            "absent",
            SeerrRequestRejected("Seerr rejected the request (HTTP 400); it was not accepted."),
            "not-read-after-rejection",
        )
        return {"fixture_set": "request-recovery", "cases": cases}

    return asyncio.run(run())


def capture_radarr_queue() -> dict:
    """Exercise decision-relevant Radarr read outcomes without a live server."""
    sys.path[:0] = [str(REPO), str(CONTROLLER)]
    import httpx
    from controller import voice_seerr

    original_client = httpx.AsyncClient
    response_state = {"status": 200, "body": {"records": []}, "pages": {}, "timeout": False}
    requests = []

    def handler(request):
        requests.append({
            "method": request.method,
            "path": request.url.path,
            "query": parse_qs(request.url.query.decode("ascii")),
        })
        if response_state["timeout"]:
            raise httpx.ReadTimeout("synthetic Radarr timeout", request=request)
        page = int(parse_qs(request.url.query.decode("ascii")).get("page", ["1"])[0])
        return httpx.Response(
            response_state["status"],
            json=response_state["pages"].get(page, response_state["body"]),
            request=request,
        )

    def client_factory(**kwargs):
        return original_client(transport=httpx.MockTransport(handler), **kwargs)

    voice_seerr.httpx.AsyncClient = client_factory

    async def run():
        cases = []

        async def observe(case_id, input_summary, *, status=200, body=None, pages=None, timeout=False):
            response_state.update({
                "status": status,
                "body": {} if body is None else body,
                "pages": {} if pages is None else pages,
                "timeout": timeout,
            })
            before = len(requests)
            result = await voice_seerr.download_status(
                "http://127.0.0.1:7878", "fixture-key", 20,
            )
            cases.append({
                "id": case_id,
                "provider": "radarr",
                "method": "media.radarr.download_status",
                "operation": "read_job",
                "input": input_summary,
                "rpc_request": {"tmdb_id": 20},
                "rpc_response": (
                    None if result is None else {"state": result[0], "message": result[1]}
                ),
                "rpc_response_mapping": "Python (state, message) tuple to the typed RPC object",
                "request": requests[before:],
                "result": result,
            })

        try:
            await observe(
                "radarr.matching-queue-eta",
                {"matching_tmdb_id": 20, "status": "downloading", "timeleft": "00:08:00"},
                body={"records": [
                    {"movie": {"tmdbId": 10}, "status": "downloading", "timeleft": "00:01:00"},
                    {"movie": {"tmdbId": 20}, "status": "downloading", "timeleft": "00:08:00"},
                ]},
            )
            await observe(
                "radarr.complete-read-no-match",
                {"complete_queue": True, "matching_tmdb_id_present": False},
                body={"records": [{"movie": {"tmdbId": 10}, "status": "downloading"}]},
            )
            await observe(
                "radarr.paged-complete-read-no-match",
                {"records_returned": 120, "total_records": 120, "matching_tmdb_id_present": False},
                pages={
                    1: {"records": [{}] * 100, "totalRecords": 120},
                    2: {"records": [{}] * 20, "totalRecords": 120},
                },
            )
            await observe(
                "radarr.full-page-without-total-is-incomplete",
                {"records_returned": 100, "total_records": None, "matching_tmdb_id_present": False},
                body={"records": [{}] * 100},
            )
            await observe(
                "radarr.match-on-second-page",
                {"matching_tmdb_id": 20, "page": 2, "total_records": 120},
                pages={
                    1: {"records": [{}] * 100, "totalRecords": 120},
                    2: {"records": [{
                        "movie": {"tmdbId": 20}, "status": "downloading", "timeleft": "00:08:00",
                    }], "totalRecords": 120},
                },
            )
            await observe(
                "radarr.pagination-page-bound",
                {"total_records": 1000, "matching_tmdb_id_present": False, "max_pages": voice_seerr.RADARR_QUEUE_MAX_PAGES},
                body={"records": [{}] * 100, "totalRecords": 1000},
            )
            await observe(
                "radarr.queue-changed-between-pages",
                {"total_records_page_1": 200, "total_records_page_2": 250},
                pages={
                    1: {"records": [{}] * 100, "totalRecords": 200},
                    2: {"records": [{}] * 100, "totalRecords": 250},
                },
            )
            await observe(
                "radarr.matching-download-failed",
                {"matching_tmdb_id": 20, "tracked_download_state": "importFailed"},
                body={"records": [{
                    "movie": {"tmdbId": 20}, "status": "queued",
                    "trackedDownloadState": "importFailed",
                }]},
            )
            await observe(
                "radarr.authentication-rejected-unknown",
                {"provider_response": "HTTP 401"},
                status=401,
                body={"message": "unauthorized"},
            )
            await observe(
                "radarr.malformed-response-unknown",
                {"provider_response": "records is not an object"},
                body=[{"movie": {"tmdbId": 20}}],
            )
            await observe(
                "radarr.provider-timeout-unknown",
                {"provider_response": "timeout"},
                timeout=True,
            )
        finally:
            voice_seerr.httpx.AsyncClient = original_client

        return {"fixture_set": "radarr-queue-observation", "cases": cases}

    return asyncio.run(run())


def capture_seerr_feed() -> dict:
    """Capture newest-cursor bootstrap and viewer-filtered Seerr request feed."""
    sys.path[:0] = [str(REPO), str(CONTROLLER)]
    import httpx
    from controller.voice_seerr import Movie, Seerr, SeerrError

    original_client = httpx.AsyncClient
    requests = []
    request_mode = {
        "already_exists": True, "search_status": 200, "movie_status": 200,
    }
    def handler(request):
        path = request.url.path.removeprefix("/api/v1")
        query = parse_qs(request.url.query.decode("ascii"))
        requests.append({"method": request.method, "path": path, "query": query})
        if path == "/search":
            if request_mode["search_status"] != 200:
                return httpx.Response(
                    request_mode["search_status"],
                    json={"message": "synthetic private Seerr search detail"}, request=request,
                )
            body = {"results": [
                {"id": 329865, "mediaType": "movie", "title": "Arrival", "releaseDate": "2016-09-02"},
                {"id": 999001, "mediaType": "movie", "title": "Arrival", "releaseDate": "2014-01-01"},
                {"id": 999002, "mediaType": "tv", "title": "Arrival", "releaseDate": "2016-09-02"},
            ]}
        elif path == "/request" and request.method == "POST":
            body = {"id": 43}
        elif path == "/request" and query.get("take") == ["1"]:
            body = {"results": [{"id": 41}]}
        elif path == "/request" and query.get("take") == ["50"]:
            body = {"results": [
                {"id": 45, "type": "movie", "is4k": False, "requestedBy": {"id": 8}, "media": {"tmdbId": 2005}, "status": 2, "createdAt": "2026-01-05T00:00:00+00:00"},
                {"id": 44, "type": "movie", "is4k": True, "requestedBy": {"id": 7}, "media": {"tmdbId": 2004}, "status": 2, "createdAt": "2026-01-04T00:00:00+00:00"},
                {"id": 43, "type": "movie", "is4k": False, "requestedBy": {"id": 7}, "media": {"tmdbId": 2003}, "status": 4, "createdAt": "2026-01-03T00:00:00+00:00"},
                {"id": 42, "type": "movie", "is4k": False, "requestedBy": {"id": 7}, "media": {"tmdbId": 2002}, "status": 2, "createdAt": "2026-01-02T00:00:00+00:00"},
                {"id": 41, "type": "movie", "is4k": False, "requestedBy": {"id": 7}, "media": {"tmdbId": 2001}, "status": 2, "createdAt": "2026-01-01T00:00:00+00:00"},
            ]}
        elif path == "/movie/2002":
            if request_mode["movie_status"] != 200:
                return httpx.Response(
                    request_mode["movie_status"],
                    json={"message": "synthetic private Seerr status detail"}, request=request,
                )
            media_info = (
                {
                    "status": 2,
                    "requests": [
                        {"id": 42, "is4k": False, "status": 2, "requestedBy": {"id": 7}},
                        {"id": 43, "is4k": True, "status": 2, "requestedBy": {"id": 7}},
                        {"id": 44, "is4k": False, "status": 2, "requestedBy": {"id": 8}},
                    ],
                }
                if request_mode["already_exists"] else {"status": 1, "requests": []}
            )
            body = {
                "title": "Example Film", "releaseDate": "2020-06-01",
                "mediaInfo": media_info,
            }
        else:
            return httpx.Response(404, json={}, request=request)
        return httpx.Response(200, json=body, request=request)

    def client_factory(**kwargs):
        return original_client(transport=httpx.MockTransport(handler), **kwargs)
    httpx.AsyncClient = client_factory

    async def run():
        try:
            seerr = Seerr("http://127.0.0.1:5055", "fixture-key", 7)
            failed_search_start = len(requests)
            request_mode["search_status"] = 503
            try:
                await seerr.find("Unavailable (2020)")
            except SeerrError as exc:
                failed_search_error = str(exc)
            else:
                raise RuntimeError("synthetic Seerr search failure unexpectedly succeeded")
            request_mode["search_status"] = 200
            failed_search_requests = requests[failed_search_start:]

            failed_status_start = len(requests)
            request_mode["movie_status"] = 503
            try:
                await seerr.status(Movie(2002, "Example Film", "2020"))
            except SeerrError as exc:
                failed_status_error = str(exc)
            else:
                raise RuntimeError("synthetic Seerr status failure unexpectedly succeeded")
            request_mode["movie_status"] = 200
            failed_status_requests = requests[failed_status_start:]

            find_start = len(requests)
            found_movies = await seerr.find("Arrival (2016)")
            find_requests = requests[find_start:]
            found_results = [
                {"id": item.id, "title": item.title, "year": item.year}
                for item in found_movies
            ]
            status_start = len(requests)
            movie = Movie(2002, "Example Film", "2020")
            status, existing = await seerr.status(movie)
            status_requests = requests[status_start:]
            status_result = {
                "status": status,
                "existing": existing,
                "request_id": seerr.last_request_id,
            }
            request_movie = {"id": movie.id, "title": movie.title, "year": movie.year}
            idempotency_key = "fixture-work-tmdb-2002"
            existing_request_start = len(requests)
            already_exists_message = await seerr.request(movie)
            already_exists_provider_requests = requests[existing_request_start:]
            already_exists_request_id = seerr.last_request_id
            request_mode["already_exists"] = False
            created_request_start = len(requests)
            requested_message = await seerr.request(movie)
            created_provider_requests = requests[created_request_start:]
            created_request_id = seerr.last_request_id
            bootstrap_start = len(requests)
            bootstrap, bootstrap_items = await seerr.requested_movies(None)
            bootstrap_requests = requests[bootstrap_start:]
            feed_start = len(requests)
            cursor, movies = await seerr.requested_movies(bootstrap)
            return {
                "fixture_set": "seerr-request-feed",
                "cases": [
                    {
                        "id": "seerr.find-provider-failure-not-no-match",
                        "method": "media.seerr.find",
                        "input": {"query": "Unavailable (2020)"},
                        "request": failed_search_requests,
                        "error": failed_search_error,
                        "empty_result_reported": False,
                        "provider_detail_serialized": False,
                    },
                    {
                        "id": "seerr.status-provider-failure-not-absent",
                        "method": "media.seerr.status",
                        "input": {"movie": {"id": 2002, "title": "Example Film", "year": "2020"}},
                        "request": failed_status_requests,
                        "error": failed_status_error,
                        "absence_reported": False,
                        "provider_detail_serialized": False,
                    },
                    {
                        "id": "seerr.find-exact-movie-and-year",
                        "method": "media.seerr.find",
                        "input": {"query": "Arrival (2016)"},
                        "rpc_request": {"query": "Arrival (2016)"},
                        "rpc_response": found_results,
                        "request": find_requests,
                        "result": found_results,
                    },
                    {
                        "id": "seerr.status-selects-viewer-request",
                        "method": "media.seerr.status",
                        "input": {"movie": {"id": movie.id, "title": movie.title, "year": movie.year}},
                        "rpc_request": {"movie": {"id": movie.id, "title": movie.title, "year": movie.year}},
                        "rpc_response": status_result,
                        "request": status_requests,
                        "result": status_result,
                    },
                    {
                        "id": "seerr.request-already-exists",
                        "method": "media.seerr.request",
                        "input": {"movie": request_movie, "idempotency_key": idempotency_key},
                        "rpc_request": {"movie": request_movie, "idempotency_key": idempotency_key},
                        "rpc_response": {
                            "outcome": "already_exists",
                            "message": already_exists_message,
                            "request_id": already_exists_request_id,
                        },
                        "provider_requests": already_exists_provider_requests,
                        "provider_write_count": 0,
                        "result": {"message": already_exists_message, "request_id": already_exists_request_id},
                    },
                    {
                        "id": "seerr.request-created",
                        "method": "media.seerr.request",
                        "input": {"movie": request_movie, "idempotency_key": idempotency_key},
                        "rpc_request": {"movie": request_movie, "idempotency_key": idempotency_key},
                        "rpc_response": {
                            "outcome": "requested",
                            "message": requested_message,
                            "request_id": created_request_id,
                        },
                        "provider_requests": created_provider_requests,
                        "provider_write_count": sum(row["method"] == "POST" for row in created_provider_requests),
                        "result": {"message": requested_message, "request_id": created_request_id},
                    },
                    {
                        "id": "seerr.bootstrap-at-newest",
                        "method": "media.seerr.requested_movies",
                        "input": {"cursor": None},
                        "rpc_request": {"after_id": None},
                        "rpc_response": {"cursor": bootstrap, "movies": []},
                        "request": bootstrap_requests,
                        "result": {"cursor": bootstrap, "items": [
                            {"request_id": request_id, "movie": {"id": movie.id, "title": movie.title, "year": movie.year}, "created_at": created}
                            for request_id, movie, created in bootstrap_items
                        ]},
                    },
                    {
                        "id": "seerr.viewer-eligible-feed",
                        "method": "media.seerr.requested_movies",
                        "input": {"cursor": bootstrap},
                        "rpc_request": {"after_id": bootstrap},
                        "rpc_response": {"cursor": cursor, "movies": [
                            {"request_id": request_id, "movie": {"id": movie.id, "title": movie.title, "year": movie.year}, "requested_at": created}
                            for request_id, movie, created in movies
                        ]},
                        "request": requests[feed_start:],
                        "result": {"cursor": cursor, "items": [
                            {"request_id": request_id, "movie": {"id": movie.id, "title": movie.title, "year": movie.year}, "created_at": created}
                            for request_id, movie, created in movies
                        ]},
                    },
                ],
            }
        finally:
            httpx.AsyncClient = original_client
    return asyncio.run(run())


def capture_media_provider_methods() -> dict:
    """Capture direct media-provider methods using sanitized fake transports."""
    sys.path[:0] = [str(REPO), str(CONTROLLER)]
    import httpx
    from controller.media_router import (
        KodiCommandOutcomeUnknown, KodiRpcError, MediaItem, MediaRouter,
        MediaRouterConfig, MediaRouterError,
    )

    series_id = "00000000-0000-4000-8000-000000000321"
    user_id = "00000000-0000-4000-8000-000000000654"
    requests = []
    request_mode = {"search_status": 200, "episodes_status": 200}

    def handler(request):
        requests.append({
            "method": request.method,
            "path": request.url.path,
            "query": sorted(request.url.params.multi_items()),
        })
        if request.url.path == "/Items":
            if request_mode["search_status"] != 200:
                return httpx.Response(
                    request_mode["search_status"],
                    json={"Message": "synthetic private Jellyfin search detail"}, request=request,
                )
            if request.url.params.get("searchTerm") == "Fixture Series":
                body = {"Items": [{
                    "Id": series_id, "Name": "Fixture Series", "Type": "Series",
                }]}
                return httpx.Response(200, json=body, request=request)
            body = {"Items": [
                {
                    "Id": "item-arrival-2016", "Name": "Arrival", "Type": "Movie",
                    "ProductionYear": 2016,
                    "ProviderIds": {"Tmdb": "329865"},
                    "Overview": "A linguist studies an unfamiliar arrival.",
                    "Tags": ["science fiction"], "Genres": ["Drama", "Sci-Fi"],
                    "UserData": {
                        "Played": False, "PlayCount": 0, "PlaybackPositionTicks": 12500000,
                    },
                },
            ]}
            return httpx.Response(200, json=body, request=request)
        if request.url.path == "/Items/00000000-0000-4000-8000-000000000001/PlaybackInfo":
            body = {"MediaSources": [
                {
                    "Id": "source-101", "Bitrate": 1234567,
                    "MediaStreams": [
                        {"Type": "Video", "Codec": "hevc", "Width": 1920, "Height": 1080},
                        {"Type": "Audio", "Codec": "aac", "Channels": 2},
                    ],
                },
                {"Id": "source-102", "Bitrate": None, "MediaStreams": []},
            ]}
            return httpx.Response(200, json=body, request=request)
        if request.url.path == f"/Shows/{series_id}/Episodes":
            if request_mode["episodes_status"] != 200:
                return httpx.Response(
                    request_mode["episodes_status"],
                    json={"Message": "synthetic private Jellyfin episode detail"}, request=request,
                )
            body = {"Items": [
                {
                    "Id": "episode-s01e01", "Name": "Pilot",
                    "ParentIndexNumber": 1, "IndexNumber": 1,
                    "PremiereDate": "2020-01-01T00:00:00Z",
                    "UserData": {"Played": True, "PlayCount": 1, "PlaybackPositionTicks": 0},
                },
                {
                    "Id": "episode-s01e02", "Name": "Arrival",
                    "ParentIndexNumber": 1, "IndexNumber": 2,
                    "PremiereDate": "2020-01-08T00:00:00Z",
                    "UserData": {"Played": False, "PlayCount": 0, "PlaybackPositionTicks": 9000000},
                },
            ], "TotalRecordCount": 2}
            return httpx.Response(200, json=body, request=request)
        return httpx.Response(503, json={"Message": "synthetic provider detail"}, request=request)

    original_client = httpx.AsyncClient

    def client_factory(**kwargs):
        return original_client(transport=httpx.MockTransport(handler), **kwargs)

    httpx.AsyncClient = client_factory

    async def run():
        router = MediaRouter(MediaRouterConfig(
            jellyfin_url="https://jellyfin.invalid",
            jellyfin_api_key="fixture-jellyfin-key",
            jellyfin_user_id=user_id,
        ))
        cases = []
        try:
            start = len(requests)
            items = await router.search_jellyfin("Arrival", kind="movie", limit=10, descriptions=True)
            cases.append({
                "id": "media.jellyfin.search-scoped-normalized-items",
                "method": "media.jellyfin.search",
                "input": {"query": "Arrival", "kind": "movie", "limit": 10, "descriptions": True},
                "provider_requests": requests[start:],
                "result": {"items": [
                    {
                        "id": item.id, "title": item.title, "year": item.year,
                        "kind": item.kind, "source": "jellyfin",
                        "provider_ids": item.raw.get("ProviderIds", {}),
                        "overview": item.raw.get("Overview", ""),
                        "tags": item.raw.get("Tags", []),
                        "genres": item.raw.get("Genres", []),
                        "user_data": {
                            "played": item.raw["UserData"].get("Played"),
                            "play_count": item.raw["UserData"].get("PlayCount"),
                            "playback_position_ticks": item.raw["UserData"].get("PlaybackPositionTicks"),
                        } if isinstance(item.raw.get("UserData"), dict) else {},
                    }
                    for item in items
                ]},
            })

            failed_search_start = len(requests)
            request_mode["search_status"] = 503
            try:
                await router.search_jellyfin("Unavailable", kind="movie", limit=10)
            except MediaRouterError:
                failed_search_error = "provider_failure"
            else:
                raise RuntimeError("synthetic Jellyfin search failure unexpectedly succeeded")
            request_mode["search_status"] = 200
            cases.append({
                "id": "media.jellyfin.search-provider-failure-not-no-match",
                "method": "media.jellyfin.search",
                "input": {"query": "Unavailable", "kind": "movie", "limit": 10},
                "provider_requests": requests[failed_search_start:],
                "error": failed_search_error,
                "empty_result_reported": False,
                "provider_detail_serialized": False,
            })

            start = len(requests)
            playback = await router._jellyfin(
                "/Items/00000000-0000-4000-8000-000000000001/PlaybackInfo", {"UserId": user_id},
            )
            cases.append({
                "id": "media.jellyfin.playback-info-normalizes-video-source",
                "method": "media.jellyfin.playback_info",
                "input": {"item_id": "00000000-0000-4000-8000-000000000001"},
                "provider_requests": requests[start:],
                "result": {"media_sources": [
                    {
                        "id": source.get("Id", ""),
                        "bitrate": source.get("Bitrate"),
                        "video": next((
                            {
                                key: stream.get(source_key)
                                for key, source_key in (("codec", "Codec"), ("width", "Width"), ("height", "Height"))
                                if source_key in stream
                            }
                            for stream in source.get("MediaStreams", [])
                            if stream.get("Type") == "Video"
                        ), None),
                    }
                    for source in playback.get("MediaSources", [])[:32]
                ]},
            })

            start = len(requests)
            episodes = await router._jellyfin(
                f"/Shows/{series_id}/Episodes",
                {"UserId": user_id, "Fields": "PremiereDate", "EnableUserData": "true"},
            )
            cases.append({
                "id": "media.jellyfin.list-episodes-preserves-page-facts",
                "method": "media.jellyfin.list_episodes",
                "input": {"series_id": series_id, "start_index": 0, "limit": 500},
                "provider_requests": requests[start:],
                "result": {
                    "total": episodes.get("TotalRecordCount", len(episodes.get("Items", []))),
                    "episodes": [
                        {
                            "id": row.get("Id", ""), "name": row.get("Name"),
                            "season": row.get("ParentIndexNumber"),
                            "episode": row.get("IndexNumber"),
                            "premiere_date": row.get("PremiereDate"),
                            "user_data": {
                                key: row.get("UserData", {}).get(source_key)
                                for key, source_key in (("played", "Played"), ("play_count", "PlayCount"),
                                                       ("playback_position_ticks", "PlaybackPositionTicks"))
                                if source_key in row.get("UserData", {})
                            },
                        }
                        for row in episodes.get("Items", [])[:500]
                    ],
                },
            })

            start = len(requests)
            request_mode["episodes_status"] = 503
            try:
                await router._jellyfin(
                    f"/Shows/{series_id}/Episodes",
                    {"UserId": user_id, "Fields": "PremiereDate", "EnableUserData": "true"},
                )
            except MediaRouterError:
                episodes_error = "provider_failure"
            else:
                raise RuntimeError("synthetic Jellyfin episode-list failure unexpectedly succeeded")
            request_mode["episodes_status"] = 200
            cases.append({
                "id": "media.jellyfin.list-episodes-provider-failure-sanitized",
                "method": "media.jellyfin.list_episodes",
                "input": {"series_id": series_id, "start_index": 0, "limit": 500},
                "provider_requests": requests[start:],
                "error": episodes_error,
                "provider_detail_serialized": False,
            })

            from types import SimpleNamespace
            from controller.voice_sequences import handle_sequence

            start = len(requests)
            request_mode["episodes_status"] = 503
            with tempfile.TemporaryDirectory(prefix="ozma-m0-sequence-") as sequence_dir:
                sequence_config = SimpleNamespace(
                    jellyfin=SimpleNamespace(
                        origin="https://jellyfin.invalid", user_id=user_id,
                        display_socket="/tmp/ozma-m0-unused-display.sock",
                    ),
                    sequences=SimpleNamespace(
                        state_path=Path(sequence_dir) / "sequences.json",
                        playlists={"failing series": ["series:Fixture Series"]},
                    ),
                )
                sequence_response = await handle_sequence(
                    "what is next in failing series", sequence_config, "fixture-jellyfin-token",
                )
            request_mode["episodes_status"] = 200
            expected_sequence_error = (
                "I could not confirm the Jellyfin library, playlist state, or display response."
            )
            if sequence_response != expected_sequence_error:
                raise RuntimeError("voice sequence leaked or changed the sanitized provider failure")
            cases.append({
                "id": "media.voice.sequence-list-episodes-provider-failure-sanitized",
                "method": "media.voice.sequence",
                "input": {"text": "what is next in failing series"},
                "provider_requests": requests[start:],
                "result": {"message": sequence_response},
                "provider_detail_serialized": False,
            })

            start = len(requests)
            try:
                await router._jellyfin("/Items/item-unavailable/PlaybackInfo", {"UserId": user_id})
            except MediaRouterError:
                error = "unavailable"
            else:
                raise RuntimeError("synthetic Jellyfin provider failure unexpectedly succeeded")
            cases.append({
                "id": "media.jellyfin.playback-info-provider-failure-sanitized",
                "method": "media.jellyfin.playback_info",
                "input": {"item_id": "item-unavailable"},
                "provider_requests": requests[start:],
                "error": error,
                "provider_detail_serialized": False,
            })

            home_assistant_requests = []
            tv_state = {
                "value": "off", "status": 200, "turn_on_status": 200,
                "turn_on_transport_error": False, "turn_on_applies_before_lost": False,
            }

            def home_assistant_handler(request):
                path = request.url.path
                record = {
                    "method": request.method,
                    "path": path,
                    "query": sorted(request.url.params.multi_items()),
                }
                if request.method == "POST":
                    record["body"] = json.loads(request.content)
                home_assistant_requests.append(record)
                if request.method == "POST" and tv_state["turn_on_transport_error"]:
                    if tv_state["turn_on_applies_before_lost"]:
                        tv_state["value"] = "on"
                    raise httpx.ConnectError("synthetic private wake connection detail", request=request)
                if request.method == "POST" and 200 <= tv_state["turn_on_status"] < 300:
                    tv_state["value"] = "on"
                if path == "/api/states/media_player.lounge_tv":
                    if tv_state["status"] != 200:
                        return httpx.Response(
                            tv_state["status"], text="synthetic state-read failure", request=request,
                        )
                    return httpx.Response(
                        200, json={"entity_id": "media_player.lounge_tv", "state": tv_state["value"]},
                        request=request,
                    )
                if path == "/api/services/media_player/turn_on":
                    return httpx.Response(tv_state["turn_on_status"], json=[], request=request)
                return httpx.Response(404, json={"message": "synthetic detail"}, request=request)

            original_client_factory = httpx.AsyncClient

            def home_assistant_client_factory(**kwargs):
                return original_client(
                    transport=httpx.MockTransport(home_assistant_handler), **kwargs,
                )

            httpx.AsyncClient = home_assistant_client_factory
            try:
                home_assistant_router = MediaRouter(MediaRouterConfig(
                    ha_url="https://home-assistant.invalid",
                    ha_token="fixture-home-assistant-token",
                    tv_entity="media_player.lounge_tv",
                ))
                await home_assistant_router._ensure_tv_on()
                cases.append({
                    "id": "media.home_assistant.wake-tv-with-state-readback",
                    "provider": "home_assistant",
                    "method": "media_router._ensure_tv_on",
                    "input": {"entity_id": "media_player.lounge_tv", "initial_state": "off"},
                    "provider_requests": list(home_assistant_requests),
                    "result": {"final_state": tv_state["value"]},
                })
                home_assistant_requests.clear()
                tv_state["value"] = "on"
                await home_assistant_router._ensure_tv_on()
                cases.append({
                    "id": "media.home_assistant.already-on-does-not-write",
                    "provider": "home_assistant",
                    "method": "media_router._ensure_tv_on",
                    "input": {"entity_id": "media_player.lounge_tv", "initial_state": "on"},
                    "provider_requests": list(home_assistant_requests),
                    "result": {"final_state": tv_state["value"]},
                })
                home_assistant_requests.clear()
                tv_state.update(value="off", status=503)
                await home_assistant_router._ensure_tv_on()
                cases.append({
                    "id": "media.home_assistant.state-read-failure-does-not-wake",
                    "provider": "home_assistant",
                    "method": "media_router._ensure_tv_on",
                    "input": {"entity_id": "media_player.lounge_tv", "state_read_status": 503},
                    "provider_requests": list(home_assistant_requests),
                    "result": {"wake_command_sent": any(
                        request["method"] == "POST" for request in home_assistant_requests
                    )},
                    "provider_detail_serialized": False,
                })
                home_assistant_requests.clear()
                tv_state.update(value="off", status=200, turn_on_status=503)
                await home_assistant_router._ensure_tv_on()
                cases.append({
                    "id": "media.home_assistant.turn-on-failure-remains-off",
                    "provider": "home_assistant",
                    "method": "media_router._ensure_tv_on",
                    "input": {"entity_id": "media_player.lounge_tv", "initial_state": "off", "turn_on_status": 503},
                    "provider_requests": list(home_assistant_requests),
                    "result": {
                        "final_state": tv_state["value"],
                        "turn_on_attempts": sum(request["method"] == "POST" for request in home_assistant_requests),
                    },
                    "provider_detail_serialized": False,
                })
                home_assistant_requests.clear()
                tv_state.update(
                    value="off", status=200, turn_on_transport_error=True,
                    turn_on_applies_before_lost=True,
                )
                await home_assistant_router._ensure_tv_on()
                cases.append({
                    "id": "media.home_assistant.turn-on-lost-reply-resolves-by-readback",
                    "provider": "home_assistant",
                    "method": "media_router._ensure_tv_on",
                    "input": {"entity_id": "media_player.lounge_tv", "initial_state": "off", "turn_on_transport": "connect_error", "effect_applied_before_reply_loss": True},
                    "provider_requests": list(home_assistant_requests),
                    "result": {
                        "final_state": tv_state["value"],
                        "turn_on_attempts": sum(request["method"] == "POST" for request in home_assistant_requests),
                        "state_readbacks_after_failure": sum(
                            request["method"] == "GET"
                            for request in home_assistant_requests
                        ) - 1,
                    },
                    "provider_detail_serialized": False,
                })
                home_assistant_requests.clear()
                tv_state.update(
                    value="off", status=200, turn_on_transport_error=True,
                    turn_on_applies_before_lost=False,
                )
                await home_assistant_router._ensure_tv_on()
                cases.append({
                    "id": "media.home_assistant.turn-on-lost-reply-remains-unconfirmed",
                    "provider": "home_assistant",
                    "method": "media_router._ensure_tv_on",
                    "input": {"entity_id": "media_player.lounge_tv", "initial_state": "off", "turn_on_transport": "connect_error", "effect_applied_before_reply_loss": False},
                    "provider_requests": list(home_assistant_requests),
                    "result": {
                        "final_state": tv_state["value"],
                        "state_readbacks_after_failure": sum(
                            request["method"] == "GET"
                            for request in home_assistant_requests
                        ) - 1,
                        "turn_on_attempts": sum(request["method"] == "POST" for request in home_assistant_requests),
                    },
                    "provider_detail_serialized": False,
                })
            finally:
                httpx.AsyncClient = original_client_factory

            kodi_requests = []
            kodi_status = {"value": 200}
            kodi_rpc_error = {"value": False}
            kodi_response_mode = {"value": "active_players"}
            kodi_workflow_state = {
                "active": False, "movie_id": 46,
                "open_applies_before_lost": False,
            }
            kodi_control_state = {
                "active": True, "speed": 1, "position": 10, "duration": 300,
                "movie_id": 46, "fail_method": None, "fail_on_call": None,
                "fail_after_effect": False,
                "method_calls": {}, "players_override": None, "file": None,
            }

            def kodi_time(seconds):
                return {
                    "hours": seconds // 3600,
                    "minutes": (seconds % 3600) // 60,
                    "seconds": seconds % 60,
                    "milliseconds": 0,
                }

            def kodi_handler(request):
                payload = json.loads(request.content)
                kodi_requests.append({
                    "http_method": request.method,
                    "path": request.url.path,
                    "json": payload,
                })
                if (
                    kodi_response_mode["value"] == "player_open_transport_error"
                    and payload.get("method") == "Player.Open"
                ):
                    raise httpx.ConnectError("synthetic private connection detail", request=request)
                if (
                    kodi_response_mode["value"] == "player_open_http_503"
                    and payload.get("method") == "Player.Open"
                ):
                    return httpx.Response(503, text="synthetic private provider detail", request=request)
                if (
                    kodi_response_mode["value"] == "play_workflow_lost_open_reply"
                    and payload.get("method") == "Player.Open"
                ):
                    if kodi_workflow_state["open_applies_before_lost"]:
                        kodi_workflow_state["active"] = True
                        kodi_workflow_state["movie_id"] = int(
                            (payload.get("params", {}).get("item") or {}).get("movieid", 0)
                        )
                    raise httpx.ConnectError("synthetic private Player.Open reply loss", request=request)
                if kodi_response_mode["value"] == "control_workflow":
                    method = payload.get("method")
                    params = payload.get("params") or {}
                    method_calls = kodi_control_state["method_calls"]
                    method_calls[method] = method_calls.get(method, 0) + 1
                    fail_on_call = kodi_control_state["fail_on_call"]
                    if (
                        kodi_control_state["fail_method"] == method
                        and (fail_on_call is None or method_calls[method] == fail_on_call)
                    ):
                        if kodi_control_state["fail_after_effect"]:
                            if method == "Player.PlayPause":
                                kodi_control_state["speed"] = 1 if params.get("play") else 0
                            elif method == "Player.Seek":
                                time_value = params.get("value", {}).get("time", {})
                                kodi_control_state["position"] = (
                                    int(time_value.get("hours", 0)) * 3600
                                    + int(time_value.get("minutes", 0)) * 60
                                    + int(time_value.get("seconds", 0))
                                )
                            elif method == "Player.Stop":
                                kodi_control_state["active"] = False
                        raise httpx.ConnectError("synthetic private control failure", request=request)
                    if method == "Player.GetActivePlayers":
                        players_override = kodi_control_state["players_override"]
                        result = (players_override if players_override is not None else
                                  ([{"playerid": 8, "type": "video"}]
                                   if kodi_control_state["active"] else []))
                    elif method == "Player.GetItem":
                        result = {"item": {
                            "id": kodi_control_state["movie_id"],
                            "type": "movie", "label": "Solaris",
                            **({"file": kodi_control_state["file"]}
                               if kodi_control_state["file"] else {}),
                        }}
                    elif method == "Player.GetProperties":
                        result = {
                            "time": kodi_time(kodi_control_state["position"]),
                            "totaltime": kodi_time(kodi_control_state["duration"]),
                            "speed": kodi_control_state["speed"],
                        }
                    elif method == "Player.PlayPause":
                        kodi_control_state["speed"] = 1 if params.get("play") else 0
                        result = {"speed": kodi_control_state["speed"]}
                    elif method == "Player.Seek":
                        time_value = params.get("value", {}).get("time", {})
                        kodi_control_state["position"] = (
                            int(time_value.get("hours", 0)) * 3600
                            + int(time_value.get("minutes", 0)) * 60
                            + int(time_value.get("seconds", 0))
                        )
                        result = {"time": kodi_time(kodi_control_state["position"])}
                    elif method == "Player.Stop":
                        kodi_control_state["active"] = False
                        result = "OK"
                    else:
                        result = {}
                    return httpx.Response(200, json={
                        "jsonrpc": "2.0", "id": payload.get("id"), "result": result,
                    }, request=request)
                if kodi_response_mode["value"] == "transport_error":
                    raise httpx.ConnectError("synthetic private connection detail", request=request)
                if kodi_status["value"] >= 400:
                    return httpx.Response(kodi_status["value"], text="synthetic detail", request=request)
                if kodi_response_mode["value"] == "invalid_json":
                    return httpx.Response(200, text="synthetic private malformed body", request=request)
                if kodi_response_mode["value"] == "invalid_shape":
                    return httpx.Response(200, json=["synthetic private provider data"], request=request)
                if kodi_response_mode["value"] in {
                    "play_workflow_success", "play_workflow_lost_open_reply",
                    "player_open_transport_error", "player_open_http_503",
                }:
                    method = payload.get("method")
                    if method == "Player.GetActivePlayers":
                        result = ([{"playerid": 7, "type": "video"}]
                                  if kodi_workflow_state["active"] else [])
                    elif method == "GUI.GetProperties":
                        result = {"currentwindow": {"id": 10000}}
                    elif method == "Player.Open":
                        kodi_workflow_state["active"] = True
                        result = "OK"
                    elif method == "Player.GetItem":
                        result = {"item": {
                            "id": kodi_workflow_state["movie_id"],
                            "type": "movie", "label": "Solaris",
                        }}
                    else:
                        result = {}
                    return httpx.Response(200, json={
                        "jsonrpc": "2.0", "id": payload.get("id"), "result": result,
                    }, request=request)
                if payload.get("method") == "VideoLibrary.GetMovieDetails":
                    return httpx.Response(200, json={
                        "jsonrpc": "2.0", "id": payload.get("id"),
                        "result": {"moviedetails": {"resume": {"position": 0}}},
                    }, request=request)
                if kodi_rpc_error["value"]:
                    return httpx.Response(200, json={
                        "jsonrpc": "2.0", "id": payload.get("id"),
                        "error": {"code": -32601, "message": "synthetic private provider text"},
                    }, request=request)
                return httpx.Response(200, json={
                    "jsonrpc": "2.0", "id": payload.get("id"),
                    "result": [{"playerid": 1, "type": "video"}],
                }, request=request)

            outer_client_factory = httpx.AsyncClient

            def kodi_client_factory(**kwargs):
                return original_client(transport=httpx.MockTransport(kodi_handler), **kwargs)

            httpx.AsyncClient = kodi_client_factory
            try:
                kodi_router = MediaRouter(MediaRouterConfig(
                    kodi_url="https://kodi.invalid",
                    kodi_user="fixture-kodi-user",
                    kodi_password="fixture-kodi-password",
                ))
                active_players = await kodi_router._kodi("Player.GetActivePlayers")
                cases.append({
                    "id": "media.kodi.active-player-json-rpc-read",
                    "provider": "kodi",
                    "method": "Player.GetActivePlayers",
                    "input": {"params": {}},
                    "provider_requests": list(kodi_requests),
                    "result": active_players,
                })

                kodi_requests.clear()
                kodi_status["value"] = 401
                try:
                    await kodi_router._kodi("Player.GetActivePlayers")
                except MediaRouterError:
                    kodi_error = "credentials_rejected"
                else:
                    raise RuntimeError("synthetic Kodi credential failure unexpectedly succeeded")
                cases.append({
                    "id": "media.kodi.authentication-failure-sanitized",
                    "provider": "kodi",
                    "method": "Player.GetActivePlayers",
                    "input": {"params": {}},
                    "provider_requests": list(kodi_requests),
                    "error": kodi_error,
                    "provider_detail_serialized": False,
                })

                kodi_requests.clear()
                kodi_status["value"] = 503
                try:
                    await kodi_router._kodi("Player.GetActivePlayers")
                except MediaRouterError as exc:
                    kodi_error = str(exc)
                else:
                    raise RuntimeError("synthetic Kodi server failure unexpectedly succeeded")
                cases.append({
                    "id": "media.kodi.server-failure-sanitized",
                    "provider": "kodi",
                    "method": "Player.GetActivePlayers",
                    "input": {"params": {}},
                    "provider_requests": list(kodi_requests),
                    "error": kodi_error,
                    "provider_detail_serialized": False,
                })

                kodi_requests.clear()
                kodi_status["value"] = 200
                kodi_rpc_error["value"] = True
                try:
                    await kodi_router._kodi("Player.GetActivePlayers")
                except KodiRpcError as exc:
                    kodi_rpc_code = exc.code
                else:
                    raise RuntimeError("synthetic Kodi JSON-RPC error unexpectedly succeeded")
                cases.append({
                    "id": "media.kodi.json-rpc-error-sanitized",
                    "provider": "kodi",
                    "method": "Player.GetActivePlayers",
                    "input": {"params": {}},
                    "provider_requests": list(kodi_requests),
                    "error": {"kind": "json_rpc", "code": kodi_rpc_code},
                    "provider_detail_serialized": False,
                })

                kodi_requests.clear()
                kodi_rpc_error["value"] = False
                kodi_response_mode["value"] = "transport_error"
                try:
                    await kodi_router._kodi("Player.GetActivePlayers")
                except MediaRouterError as exc:
                    kodi_error = str(exc)
                else:
                    raise RuntimeError("synthetic Kodi transport failure unexpectedly succeeded")
                cases.append({
                    "id": "media.kodi.transport-failure-sanitized",
                    "provider": "kodi",
                    "method": "Player.GetActivePlayers",
                    "input": {"params": {}},
                    "provider_requests": list(kodi_requests),
                    "error": kodi_error,
                    "provider_detail_serialized": False,
                })

                kodi_requests.clear()
                kodi_response_mode["value"] = "invalid_json"
                try:
                    await kodi_router._kodi("Player.GetActivePlayers")
                except MediaRouterError as exc:
                    kodi_error = str(exc)
                else:
                    raise RuntimeError("synthetic Kodi invalid JSON unexpectedly succeeded")
                cases.append({
                    "id": "media.kodi.invalid-json-response-sanitized",
                    "provider": "kodi",
                    "method": "Player.GetActivePlayers",
                    "input": {"params": {}},
                    "provider_requests": list(kodi_requests),
                    "error": kodi_error,
                    "provider_detail_serialized": False,
                })

                kodi_requests.clear()
                kodi_response_mode["value"] = "invalid_shape"
                try:
                    await kodi_router._kodi("Player.GetActivePlayers")
                except MediaRouterError as exc:
                    kodi_error = str(exc)
                else:
                    raise RuntimeError("synthetic Kodi invalid JSON-RPC shape unexpectedly succeeded")
                cases.append({
                    "id": "media.kodi.invalid-json-rpc-shape-sanitized",
                    "provider": "kodi",
                    "method": "Player.GetActivePlayers",
                    "input": {"params": {}},
                    "provider_requests": list(kodi_requests),
                    "error": kodi_error,
                    "provider_detail_serialized": False,
                })

                kodi_requests.clear()
                kodi_status["value"] = 200
                kodi_response_mode["value"] = "transport_error"
                try:
                    await kodi_router._kodi("Player.Open", {"item": {"movieid": 42}})
                except KodiCommandOutcomeUnknown:
                    kodi_outcome = "outcome_unknown"
                else:
                    raise RuntimeError("lost Kodi Player.Open reply was not marked unknown")
                cases.append({
                    "id": "media.kodi.player-open-lost-transport-reply-no-retry",
                    "provider": "kodi",
                    "method": "Player.Open",
                    "input": {"item": {"movieid": 42}},
                    "provider_requests": list(kodi_requests),
                    "outcome": kodi_outcome,
                    "attempts": len(kodi_requests),
                    "provider_detail_serialized": False,
                })

                kodi_requests.clear()
                kodi_response_mode["value"] = "active_players"
                kodi_status["value"] = 503
                try:
                    await kodi_router._kodi("Player.Open", {"item": {"movieid": 43}})
                except KodiCommandOutcomeUnknown:
                    kodi_outcome = "outcome_unknown"
                else:
                    raise RuntimeError("Kodi Player.Open HTTP 503 was not marked unknown")
                cases.append({
                    "id": "media.kodi.player-open-server-error-no-retry",
                    "provider": "kodi",
                    "method": "Player.Open",
                    "input": {"item": {"movieid": 43}},
                    "provider_requests": list(kodi_requests),
                    "outcome": kodi_outcome,
                    "attempts": len(kodi_requests),
                    "provider_detail_serialized": False,
                })

                async def no_op():
                    return None

                control_router = MediaRouter(kodi_router.config)
                kodi_response_mode["value"] = "control_workflow"
                kodi_status["value"] = 200
                kodi_rpc_error["value"] = False
                control_cases = [
                    ("pause", 1, 10, None, 1, "confirmed"),
                    ("pause-already-paused", 0, 10, None, 0, "confirmed"),
                    ("resume", 0, 10, None, 1, "confirmed"),
                    ("seek", 1, 10, 20, 1, "confirmed"),
                    ("stop", 1, 10, None, 1, "stopped"),
                ]
                for case_id, speed, position, seek_to, expected_effects, expected_status in control_cases:
                    kodi_requests.clear()
                    kodi_control_state.update(
                        active=True, speed=speed, position=position, duration=300,
                        movie_id=46, fail_method=None, fail_on_call=None,
                        method_calls={}, players_override=None, file=None,
                    )
                    control_result = await control_router.control(
                        "seek" if case_id == "seek" else
                        "resume" if case_id == "resume" else
                        "stop" if case_id == "stop" else "pause",
                        **({"position_seconds": seek_to} if seek_to is not None else {}),
                    )
                    effect_method = {
                        "pause": "Player.PlayPause",
                        "pause-already-paused": "Player.PlayPause",
                        "resume": "Player.PlayPause",
                        "seek": "Player.Seek",
                        "stop": "Player.Stop",
                    }[case_id]
                    effect_attempts = sum(
                        request["json"].get("method") == effect_method
                        for request in kodi_requests
                    )
                    if (
                        control_result.get("status") != expected_status
                        or effect_attempts != expected_effects
                    ):
                        raise RuntimeError(f"Kodi control workflow parity failed for {case_id}")
                    cases.append({
                        "id": f"media.kodi.control-workflow-{case_id}",
                        "provider": "kodi",
                        "method": "media_router.control",
                        "input": {
                            "action": ("seek" if case_id == "seek" else
                                       "resume" if case_id == "resume" else
                                       "stop" if case_id == "stop" else "pause"),
                            **({"position_seconds": seek_to} if seek_to is not None else {}),
                        },
                        "provider_requests": list(kodi_requests),
                        "result": control_result,
                        "effect_method": effect_method,
                        "effect_attempts": effect_attempts,
                    })

                for case_id, failed_method in (
                    ("item-read-failure-before-effect", "Player.GetItem"),
                    ("initial-state-read-failure-before-effect", "Player.GetProperties"),
                ):
                    kodi_requests.clear()
                    kodi_control_state.update(
                        active=True, speed=1, position=10, duration=300,
                        movie_id=46, fail_method=failed_method, fail_on_call=1,
                        fail_after_effect=False, method_calls={},
                        players_override=None, file=None,
                    )
                    try:
                        await control_router.control("pause")
                    except MediaRouterError as exc:
                        control_outcome = "provider_read_failed"
                        error_class = type(exc).__name__
                    else:
                        raise RuntimeError(
                            f"Kodi {failed_method} failure before control effect was ignored"
                        )
                    effect_attempts = sum(
                        request["json"].get("method") == "Player.PlayPause"
                        for request in kodi_requests
                    )
                    if effect_attempts != 0:
                        raise RuntimeError(
                            f"Kodi control effect ran after {failed_method} failed"
                        )
                    cases.append({
                        "id": f"media.kodi.control-workflow-{case_id}",
                        "provider": "kodi",
                        "method": "media_router.control",
                        "input": {"action": "pause"},
                        "provider_requests": list(kodi_requests),
                        "outcome": control_outcome,
                        "failed_method": failed_method,
                        "error_class": error_class,
                        "effect_method": "Player.PlayPause",
                        "effect_attempts": effect_attempts,
                        "provider_detail_serialized": False,
                    })

                for case_id, players, expected_status in [
                    ("no-active-video", [], "no_active_video"),
                    ("ambiguous-active-video", [
                        {"playerid": 8, "type": "video"},
                        {"playerid": 9, "type": "video"},
                    ], "ambiguous_active_video"),
                ]:
                    kodi_requests.clear()
                    kodi_control_state.update(
                        active=True, speed=1, position=10, duration=300,
                        movie_id=46, fail_method=None, fail_on_call=None,
                        method_calls={}, players_override=players,
                    )
                    control_result = await control_router.control("pause")
                    if (
                        control_result.get("status") != expected_status
                        or len(kodi_requests) != 1
                        or kodi_requests[0]["json"].get("method") != "Player.GetActivePlayers"
                    ):
                        raise RuntimeError(f"Kodi control fail-closed parity failed for {case_id}")
                    cases.append({
                        "id": f"media.kodi.control-workflow-{case_id}-no-write",
                        "provider": "kodi",
                        "method": "media_router.control",
                        "input": {"action": "pause"},
                        "provider_requests": list(kodi_requests),
                        "result": control_result,
                        "effect_attempts": 0,
                    })

                kodi_requests.clear()
                kodi_control_state.update(
                    active=True, speed=1, position=10, duration=300,
                    movie_id=46, fail_method=None, fail_on_call=None,
                    method_calls={}, players_override=None,
                    file="https://receiver.invalid/api/v1/media/offers/other/content",
                )
                try:
                    await control_router.control(
                        "pause", offer_id="expected-offer",
                        expected_content_url=(
                            "https://receiver.invalid/api/v1/media/offers/expected/content"
                        ),
                    )
                except MediaRouterError:
                    offer_mismatch = True
                else:
                    raise RuntimeError("Kodi control accepted playback from a different offer")
                control_effects = [
                    request["json"].get("method") for request in kodi_requests
                    if request["json"].get("method") in {
                        "Player.PlayPause", "Player.Seek", "Player.Stop",
                    }
                ]
                if control_effects:
                    raise RuntimeError("Kodi offer mismatch sent a control command")
                cases.append({
                    "id": "media.kodi.control-workflow-offer-mismatch-no-write",
                    "provider": "kodi",
                    "method": "media_router.control",
                    "input": {"action": "pause", "offer_id": "expected-offer"},
                    "provider_requests": list(kodi_requests),
                    "result": {"offer_mismatch": offer_mismatch},
                    "effect_attempts": len(control_effects),
                    "item_path_serialized": False,
                })

                kodi_requests.clear()
                kodi_control_state.update(
                    active=True, speed=1, position=10, duration=300,
                    movie_id=46, fail_method="Player.PlayPause", fail_on_call=None,
                    method_calls={}, players_override=None, file=None,
                )
                try:
                    await control_router.control("pause")
                except KodiCommandOutcomeUnknown:
                    control_outcome = "outcome_unknown"
                else:
                    raise RuntimeError("Kodi pause transport failure was not marked unknown")
                effect_attempts = sum(
                    request["json"].get("method") == "Player.PlayPause"
                    for request in kodi_requests
                )
                if effect_attempts != 1:
                    raise RuntimeError("Kodi pause workflow retried an ambiguous control command")
                cases.append({
                    "id": "media.kodi.control-workflow-pause-lost-reply-no-retry",
                    "provider": "kodi",
                    "method": "media_router.control",
                    "input": {"action": "pause"},
                    "provider_requests": list(kodi_requests),
                    "outcome": control_outcome,
                    "effect_method": "Player.PlayPause",
                    "effect_attempts": effect_attempts,
                    "provider_detail_serialized": False,
                })

                kodi_requests.clear()
                kodi_control_state.update(
                    active=True, speed=1, position=10, duration=300,
                    movie_id=46, fail_method="Player.GetProperties", fail_on_call=2,
                    method_calls={}, players_override=None, file=None,
                )
                try:
                    await control_router.control("pause")
                except KodiCommandOutcomeUnknown:
                    control_outcome = "outcome_unknown"
                else:
                    raise RuntimeError("Kodi pause readback failure was not marked unknown")
                effect_attempts = sum(
                    request["json"].get("method") == "Player.PlayPause"
                    for request in kodi_requests
                )
                if effect_attempts != 1:
                    raise RuntimeError("Kodi pause readback failure caused a repeated control command")
                cases.append({
                    "id": "media.kodi.control-workflow-pause-readback-failure-no-retry",
                    "provider": "kodi",
                    "method": "media_router.control",
                    "input": {"action": "pause"},
                    "provider_requests": list(kodi_requests),
                    "outcome": control_outcome,
                    "failed_method": "Player.GetProperties",
                    "effect_method": "Player.PlayPause",
                    "effect_attempts": effect_attempts,
                    "provider_detail_serialized": False,
                })

                for action, effect_method, readback_method in (
                    ("seek", "Player.Seek", "Player.GetProperties"),
                    ("stop", "Player.Stop", "Player.GetActivePlayers"),
                ):
                    kodi_requests.clear()
                    kodi_control_state.update(
                        active=True, speed=1, position=10, duration=300,
                        movie_id=46, fail_method=readback_method, fail_on_call=2,
                        fail_after_effect=False, method_calls={},
                        players_override=None, file=None,
                    )
                    try:
                        await control_router.control(
                            action, **({"position_seconds": 20} if action == "seek" else {}),
                        )
                    except KodiCommandOutcomeUnknown:
                        control_outcome = "outcome_unknown"
                    else:
                        raise RuntimeError(f"Kodi {action} readback failure was not marked unknown")
                    effect_attempts = sum(
                        request["json"].get("method") == effect_method
                        for request in kodi_requests
                    )
                    if effect_attempts != 1:
                        raise RuntimeError(f"Kodi {action} readback failure caused a command retry")
                    cases.append({
                        "id": f"media.kodi.control-workflow-{action}-readback-failure-no-retry",
                        "provider": "kodi",
                        "method": "media_router.control",
                        "input": {
                            "action": action,
                            **({"position_seconds": 20} if action == "seek" else {}),
                        },
                        "provider_requests": list(kodi_requests),
                        "outcome": control_outcome,
                        "failed_method": readback_method,
                        "effect_method": effect_method,
                        "effect_attempts": effect_attempts,
                        "provider_detail_serialized": False,
                    })

                for action, effect_method in (
                    ("seek", "Player.Seek"), ("stop", "Player.Stop"),
                ):
                    kodi_requests.clear()
                    kodi_control_state.update(
                        active=True, speed=1, position=10, duration=300,
                        movie_id=46, fail_method=effect_method, fail_on_call=None,
                        method_calls={}, players_override=None, file=None,
                    )
                    try:
                        await control_router.control(
                            action, **({"position_seconds": 20} if action == "seek" else {}),
                        )
                    except KodiCommandOutcomeUnknown:
                        control_outcome = "outcome_unknown"
                    else:
                        raise RuntimeError(f"Kodi {action} transport failure was not marked unknown")
                    effect_attempts = sum(
                        request["json"].get("method") == effect_method
                        for request in kodi_requests
                    )
                    if effect_attempts != 1:
                        raise RuntimeError(f"Kodi {action} workflow retried an ambiguous control command")
                    cases.append({
                        "id": f"media.kodi.control-workflow-{action}-lost-reply-no-retry",
                        "provider": "kodi",
                        "method": "media_router.control",
                        "input": {
                            "action": action,
                            **({"position_seconds": 20} if action == "seek" else {}),
                        },
                        "provider_requests": list(kodi_requests),
                        "outcome": control_outcome,
                        "effect_method": effect_method,
                        "effect_attempts": effect_attempts,
                        "provider_detail_serialized": False,
                    })

                for action, effect_method, expected_status in (
                    ("pause", "Player.PlayPause", "confirmed"),
                    ("seek", "Player.Seek", "confirmed"),
                    ("stop", "Player.Stop", "stopped"),
                ):
                    kodi_requests.clear()
                    kodi_control_state.update(
                        active=True, speed=1, position=10, duration=300,
                        movie_id=46, fail_method=effect_method, fail_on_call=None,
                        fail_after_effect=True, method_calls={},
                        players_override=None, file=None,
                    )
                    result = await control_router.control(
                        action, **({"position_seconds": 20} if action == "seek" else {}),
                    )
                    effect_attempts = sum(
                        request["json"].get("method") == effect_method
                        for request in kodi_requests
                    )
                    if result.get("status") != expected_status or effect_attempts != 1:
                        raise RuntimeError(
                            f"Kodi {action} did not reconcile its applied lost-reply outcome"
                        )
                    cases.append({
                        "id": f"media.kodi.control-workflow-{action}-lost-reply-confirmed-by-readback",
                        "provider": "kodi",
                        "method": "media_router.control",
                        "input": {
                            "action": action,
                            **({"position_seconds": 20} if action == "seek" else {}),
                        },
                        "provider_requests": list(kodi_requests),
                        "result": result,
                        "effect_method": effect_method,
                        "effect_attempts": effect_attempts,
                        "provider_detail_serialized": False,
                    })

                playback_router = MediaRouter(kodi_router.config)
                playback_router._ensure_tv_on = no_op
                playback_router._stop_playback = no_op
                playback_router._ensure_kodi_ready = no_op
                kodi_requests.clear()
                kodi_response_mode["value"] = "play_workflow_success"
                kodi_workflow_state.update(active=False, movie_id=46)
                kodi_status["value"] = 200
                kodi_item = MediaItem("46", "Solaris", 1972, "movie", "kodi")
                resumed = await playback_router._play_kodi_item(kodi_item)
                open_attempts = sum(
                    request["json"].get("method") == "Player.Open"
                    for request in kodi_requests
                )
                if (
                    resumed
                    or open_attempts != 1
                    or not kodi_item.playback_evidence
                    or kodi_item.playback_evidence.get("provider_item_id") != "46"
                    or kodi_item.playback_evidence.get("media_type") != "movie"
                ):
                    raise RuntimeError("Kodi playback workflow success did not return exact-item readback")
                cases.append({
                    "id": "media.kodi.play-workflow-exact-item-readback",
                    "provider": "kodi",
                    "method": "media_router._play_kodi_item",
                    "input": {"provider_item_id": "46", "kind": "movie"},
                    "provider_requests": list(kodi_requests),
                    "outcome": "playing",
                    "player_open_attempts": open_attempts,
                    "playback_evidence": kodi_item.playback_evidence,
                })

                kodi_requests.clear()
                kodi_status["value"] = 200
                kodi_response_mode["value"] = "player_open_transport_error"
                kodi_workflow_state.update(active=False, movie_id=44)
                try:
                    await playback_router._play_kodi_item(
                        MediaItem("44", "Solaris", 1972, "movie", "kodi")
                    )
                except KodiCommandOutcomeUnknown:
                    workflow_outcome = "outcome_unknown"
                else:
                    raise RuntimeError("Kodi playback workflow retried a lost Player.Open reply")
                open_attempts = sum(
                    request["json"].get("method") == "Player.Open"
                    for request in kodi_requests
                )
                if open_attempts != 1:
                    raise RuntimeError("Kodi playback workflow did not make exactly one Player.Open attempt")
                cases.append({
                    "id": "media.kodi.play-workflow-lost-open-reply-no-retry",
                    "provider": "kodi",
                    "method": "media_router._play_kodi_item",
                    "input": {"provider_item_id": "44", "kind": "movie"},
                    "provider_requests": list(kodi_requests),
                    "outcome": workflow_outcome,
                    "player_open_attempts": open_attempts,
                    "provider_detail_serialized": False,
                })

                kodi_requests.clear()
                kodi_response_mode["value"] = "player_open_http_503"
                kodi_workflow_state.update(active=False, movie_id=45)
                try:
                    await playback_router._play_kodi_item(
                        MediaItem("45", "Solaris", 1972, "movie", "kodi")
                    )
                except KodiCommandOutcomeUnknown:
                    workflow_outcome = "outcome_unknown"
                else:
                    raise RuntimeError("Kodi playback workflow retried a Player.Open HTTP 503")
                open_attempts = sum(
                    request["json"].get("method") == "Player.Open"
                    for request in kodi_requests
                )
                if open_attempts != 1:
                    raise RuntimeError("Kodi playback workflow did not make exactly one Player.Open attempt")
                cases.append({
                    "id": "media.kodi.play-workflow-open-http-503-no-retry",
                    "provider": "kodi",
                    "method": "media_router._play_kodi_item",
                    "input": {"provider_item_id": "45", "kind": "movie"},
                    "provider_requests": list(kodi_requests),
                    "outcome": workflow_outcome,
                    "player_open_attempts": open_attempts,
                    "provider_detail_serialized": False,
                })

                kodi_requests.clear()
                kodi_response_mode["value"] = "play_workflow_lost_open_reply"
                kodi_workflow_state.update(
                    active=False, movie_id=47, open_applies_before_lost=True,
                )
                lost_reply_item = MediaItem("47", "Solaris", 1972, "movie", "kodi")
                await playback_router._play_kodi_item(lost_reply_item)
                open_attempts = sum(
                    request["json"].get("method") == "Player.Open"
                    for request in kodi_requests
                )
                if (
                    open_attempts != 1
                    or not lost_reply_item.playback_evidence
                    or lost_reply_item.playback_evidence.get("provider_item_id") != "47"
                ):
                    raise RuntimeError("lost Kodi Player.Open reply was not reconciled by exact-item readback")
                cases.append({
                    "id": "media.kodi.play-workflow-lost-open-reply-confirmed-by-readback",
                    "provider": "kodi",
                    "method": "media_router._play_kodi_item",
                    "input": {"provider_item_id": "47", "kind": "movie"},
                    "provider_requests": list(kodi_requests),
                    "outcome": "playing",
                    "player_open_attempts": open_attempts,
                    "playback_evidence": lost_reply_item.playback_evidence,
                    "provider_detail_serialized": False,
                })
            finally:
                httpx.AsyncClient = outer_client_factory
            return {"fixture_set": "media-provider-methods", "cases": cases}
        finally:
            httpx.AsyncClient = original_client

    return asyncio.run(run())


def capture_jellyfin_catalog_sync() -> dict:
    """Capture the production Jellyfin sync adapter against a fake HTTP transport."""
    sys.path[:0] = [str(REPO), str(CONTROLLER)]
    import httpx
    from controller.jellyfin_catalog import JellyfinCatalogAdapter, JellyfinCatalogError
    from controller.media_index import MediaIndex, ProviderMediaItem

    def item(item_id, title, saved):
        return {
            "Id": item_id, "Name": title, "Type": "Movie", "ProductionYear": 2020,
            "ProviderIds": {"Tmdb": "45745"}, "DateLastSaved": saved,
            "UserData": {"Played": False, "PlaybackPositionTicks": 42},
        }

    def request_record(request):
        return {
            "method": request.method,
            "path": request.url.path,
            "query": sorted(request.url.params.multi_items()),
        }

    initial_items = [
        item("jf-arrival", "Arrival", "2099-01-01T00:00:00Z"),
        item("jf-dune", "Dune", "2099-01-01T00:00:00Z"),
    ]
    changed_arrival = item("jf-arrival", "Arrival Revised", "2099-01-02T00:00:00Z")

    def catalog_snapshot(index):
        rows = []
        for query in ("Arrival", "Dune", "Unpublished"):
            rows.extend(index.search(
                "viewer:fixture", query, provider="jellyfin", limit=10,
            ))
        return [{
            "provider_item_id": row["provider_item_id"],
            "title": row["title"],
            "freshness": row["freshness"],
            "source_revision": row["source_revision"],
        } for row in rows]

    with tempfile.TemporaryDirectory(prefix="ozma-jellyfin-sync-m0-") as temp_dir:
        database = Path(temp_dir) / "catalog.sqlite"
        index = MediaIndex(database)
        full_requests = []

        def full_handler(request):
            full_requests.append(request_record(request))
            if request.url.path == "/Users/Me":
                return httpx.Response(200, json={"Id": "fixture-user"}, request=request)
            start = int(request.url.params["StartIndex"])
            return httpx.Response(200, json={
                "Items": initial_items[start:start + 1], "TotalRecordCount": len(initial_items),
            }, request=request)

        full_adapter = JellyfinCatalogAdapter(
            "http://127.0.0.1:8096", "fixture-token", "fixture-user", page_size=1,
            transport=httpx.MockTransport(full_handler),
        )
        full_result = asyncio.run(full_adapter.sync(index, "viewer:fixture"))
        full_snapshot = catalog_snapshot(index)
        other_principal_rows = index.search(
            "viewer:other", "Arrival", provider="jellyfin", limit=10,
        )

        delta_requests = []

        def delta_handler(request):
            delta_requests.append(request_record(request))
            if request.url.path == "/Users/Me":
                return httpx.Response(200, json={"Id": "fixture-user"}, request=request)
            return httpx.Response(200, json={
                "Items": [changed_arrival], "TotalRecordCount": 1,
            }, request=request)

        delta_adapter = JellyfinCatalogAdapter(
            "http://127.0.0.1:8096", "fixture-token", "fixture-user", page_size=10,
            incremental_overlap_seconds=300,
            transport=httpx.MockTransport(delta_handler),
        )
        delta_result = asyncio.run(delta_adapter.sync_incremental(index, "viewer:fixture"))
        delta_snapshot = catalog_snapshot(index)

        missing_saved_date = {
            "Id": "jf-fingerprint", "Name": "A Film", "Type": "Movie",
            "ProductionYear": 2020, "Overview": "Original synopsis.",
            "Genres": ["Drama"], "DateCreated": "2020-01-01T00:00:00Z",
            "UserData": {"Played": False, "PlaybackPositionTicks": 0},
        }
        source_revision = full_adapter._convert(
            missing_saved_date, "viewer:fixture",
        ).source_revision
        changed_metadata_revision = full_adapter._convert(
            {**missing_saved_date, "Overview": "Corrected synopsis."},
            "viewer:fixture",
        ).source_revision
        changed_progress_revision = full_adapter._convert(
            {**missing_saved_date, "UserData": {
                "Played": True, "PlaybackPositionTicks": 900,
            }},
            "viewer:fixture",
        ).source_revision

        invalid_year_projections = []
        for year in (1799, 3001):
            projected = full_adapter._convert({
                "Id": f"jf-invalid-year-{year}", "Name": "Unusual provider record",
                "Type": "Movie", "ProductionYear": year,
            }, "viewer:fixture")
            invalid_year_projections.append({
                "id": f"jellyfin.production-year-out-of-range-{year}",
                "provider": "jellyfin", "operation": "read_catalog_projection",
                "input": {"production_year": year},
                "result": {
                    "release_year": projected.release_year,
                    "raw_production_year": projected.raw_reference.get("ProductionYear"),
                },
            })

        partial_index = MediaIndex(Path(temp_dir) / "partial.sqlite")
        partial_index.sync("jellyfin", "viewer:fixture", [
            ProviderMediaItem(
                provider="jellyfin", provider_item_id="jf-arrival",
                principal_scope="viewer:fixture", title="Arrival", media_type="movie",
                source_revision="2099-01-01T00:00:00Z", raw_reference={"Id": "jf-arrival"},
            ),
            ProviderMediaItem(
                provider="jellyfin", provider_item_id="jf-dune",
                principal_scope="viewer:fixture", title="Dune", media_type="movie",
                source_revision="2099-01-01T00:00:00Z", raw_reference={"Id": "jf-dune"},
            ),
        ], cursor="2099-01-01T00:00:00+00:00", completed=True, full_scan=True)
        partial_requests = []

        def partial_failure_handler(request):
            partial_requests.append(request_record(request))
            if request.url.path == "/Users/Me":
                return httpx.Response(200, json={"Id": "fixture-user"}, request=request)
            if int(request.url.params["StartIndex"]) == 0:
                return httpx.Response(200, json={
                    "Items": [item("jf-staged", "Unpublished", "2099-01-01T00:00:00Z")],
                    "TotalRecordCount": 2,
                }, request=request)
            return httpx.Response(503, request=request)

        partial_adapter = JellyfinCatalogAdapter(
            "http://127.0.0.1:8096", "fixture-token", "fixture-user", page_size=1,
            transport=httpx.MockTransport(partial_failure_handler),
        )
        try:
            asyncio.run(partial_adapter.sync(partial_index, "viewer:fixture"))
            partial_error = "unexpected-success"
        except JellyfinCatalogError as exc:
            partial_error = str(exc)
        partial_snapshot = catalog_snapshot(partial_index)
        unpublished_rows = partial_index.search(
            "viewer:fixture", "Unpublished", provider="jellyfin", limit=10,
        )

        changed_total_index = MediaIndex(Path(temp_dir) / "changed-total.sqlite")
        changed_total_index.sync("jellyfin", "viewer:fixture", [
            ProviderMediaItem(
                provider="jellyfin", provider_item_id="jf-arrival",
                principal_scope="viewer:fixture", title="Arrival", media_type="movie",
                source_revision="fixture-r1", raw_reference={"Id": "jf-arrival"},
            ),
        ], cursor="fixture-cursor", completed=True, full_scan=True)
        changed_total_requests = []

        def changed_total_handler(request):
            changed_total_requests.append(request_record(request))
            if request.url.path == "/Users/Me":
                return httpx.Response(200, json={"Id": "fixture-user"}, request=request)
            start = int(request.url.params["StartIndex"])
            if start == 0:
                return httpx.Response(200, json={
                    "Items": [item("jf-first-page", "First Page", "2099-01-01T00:00:00Z")],
                    "TotalRecordCount": 2,
                }, request=request)
            return httpx.Response(200, json={
                "Items": [item("jf-second-page", "Second Page", "2099-01-01T00:00:00Z")],
                "TotalRecordCount": 3,
            }, request=request)

        changed_total_adapter = JellyfinCatalogAdapter(
            "http://127.0.0.1:8096", "fixture-token", "fixture-user", page_size=1,
            transport=httpx.MockTransport(changed_total_handler),
        )
        try:
            asyncio.run(changed_total_adapter.sync(changed_total_index, "viewer:fixture"))
            changed_total_error = "unexpected-success"
        except JellyfinCatalogError as exc:
            changed_total_error = str(exc)
        changed_total_snapshot = catalog_snapshot(changed_total_index)
        changed_total_new_rows = changed_total_index.search(
            "viewer:fixture", "First Page", provider="jellyfin", limit=10,
        )

        rejected_index = MediaIndex(Path(temp_dir) / "rejected.sqlite")
        rejected_index.sync("jellyfin", "viewer:fixture", [
            ProviderMediaItem(
                provider="jellyfin", provider_item_id="jf-arrival",
                principal_scope="viewer:fixture", title="Arrival", media_type="movie",
                source_revision="fixture-r1", raw_reference={"Id": "jf-arrival"},
            ),
        ], cursor="fixture-cursor", completed=True, full_scan=True)
        rejected_requests = []

        def rejected_handler(request):
            rejected_requests.append(request_record(request))
            return httpx.Response(401, request=request)

        rejected_adapter = JellyfinCatalogAdapter(
            "http://127.0.0.1:8096", "fixture-token", "fixture-user",
            transport=httpx.MockTransport(rejected_handler),
        )
        try:
            asyncio.run(rejected_adapter.sync(rejected_index, "viewer:fixture"))
            rejected_error = "unexpected-success"
        except JellyfinCatalogError as exc:
            rejected_error = str(exc)
        rejected_snapshot = catalog_snapshot(rejected_index)

        forbidden_index = MediaIndex(Path(temp_dir) / "forbidden.sqlite")
        forbidden_index.sync("jellyfin", "viewer:fixture", [
            ProviderMediaItem(
                provider="jellyfin", provider_item_id="jf-arrival",
                principal_scope="viewer:fixture", title="Arrival", media_type="movie",
                source_revision="fixture-r1", raw_reference={"Id": "jf-arrival"},
            ),
        ], cursor="fixture-cursor", completed=True, full_scan=True)
        forbidden_requests = []

        def forbidden_handler(request):
            forbidden_requests.append(request_record(request))
            return httpx.Response(403, request=request)

        forbidden_adapter = JellyfinCatalogAdapter(
            "http://127.0.0.1:8096", "fixture-token", "fixture-user",
            transport=httpx.MockTransport(forbidden_handler),
        )
        try:
            asyncio.run(forbidden_adapter.sync(forbidden_index, "viewer:fixture"))
            forbidden_error = "unexpected-success"
        except JellyfinCatalogError as exc:
            forbidden_error = str(exc)
        forbidden_snapshot = catalog_snapshot(forbidden_index)
        forbidden_state = forbidden_index.sync_state("jellyfin", "viewer:fixture")
        if (
            forbidden_error != "Jellyfin catalog credential is rejected."
            or len(forbidden_requests) != 1
            or forbidden_state["state"] != "revoked"
            or len(forbidden_snapshot) != 1
            or forbidden_snapshot[0]["freshness"] != "unknown"
        ):
            raise RuntimeError(
                "Jellyfin HTTP 403 did not revoke provider sync while preserving "
                "the existing catalog as unknown."
            )

        rate_limited_index = MediaIndex(Path(temp_dir) / "rate-limited.sqlite")
        rate_limited_index.sync("jellyfin", "viewer:fixture", [
            ProviderMediaItem(
                provider="jellyfin", provider_item_id="jf-arrival",
                principal_scope="viewer:fixture", title="Arrival", media_type="movie",
                source_revision="fixture-r1", raw_reference={"Id": "jf-arrival"},
            ),
        ], cursor="fixture-cursor", completed=True, full_scan=True)
        rate_limited_requests = []

        def rate_limited_handler(request):
            rate_limited_requests.append(request_record(request))
            return httpx.Response(
                429, headers={"Retry-After": "120"}, request=request,
            )

        rate_limited_adapter = JellyfinCatalogAdapter(
            "http://127.0.0.1:8096", "fixture-token", "fixture-user",
            transport=httpx.MockTransport(rate_limited_handler),
        )
        try:
            asyncio.run(rate_limited_adapter.sync(rate_limited_index, "viewer:fixture"))
            rate_limited_error = "unexpected-success"
        except JellyfinCatalogError as exc:
            rate_limited_error = str(exc)
        rate_limited_snapshot = catalog_snapshot(rate_limited_index)
        rate_limited_state = rate_limited_index.sync_state("jellyfin", "viewer:fixture")
        if (
            rate_limited_error != "Jellyfin catalog returned HTTP 429."
            or len(rate_limited_requests) != 1
            or rate_limited_state["state"] != "unavailable"
            or len(rate_limited_snapshot) != 1
            or rate_limited_snapshot[0]["freshness"] != "unknown"
        ):
            raise RuntimeError(
                "Jellyfin rate limiting retried, published an empty catalog, "
                "or failed to mark existing rows unknown."
            )

        server_error_index = MediaIndex(Path(temp_dir) / "server-error.sqlite")
        server_error_index.sync("jellyfin", "viewer:fixture", [
            ProviderMediaItem(
                provider="jellyfin", provider_item_id="jf-arrival",
                principal_scope="viewer:fixture", title="Arrival", media_type="movie",
                source_revision="fixture-r1", raw_reference={"Id": "jf-arrival"},
            ),
        ], cursor="fixture-cursor", completed=True, full_scan=True)
        server_error_requests = []

        def server_error_handler(request):
            server_error_requests.append(request_record(request))
            return httpx.Response(
                503, json={"Message": "synthetic private upstream detail"}, request=request,
            )

        server_error_adapter = JellyfinCatalogAdapter(
            "http://127.0.0.1:8096", "fixture-token", "fixture-user",
            transport=httpx.MockTransport(server_error_handler),
        )
        try:
            asyncio.run(server_error_adapter.sync(server_error_index, "viewer:fixture"))
            server_error_error = "unexpected-success"
        except JellyfinCatalogError as exc:
            server_error_error = str(exc)
        server_error_snapshot = catalog_snapshot(server_error_index)
        server_error_state = server_error_index.sync_state("jellyfin", "viewer:fixture")
        if (
            server_error_error != "Jellyfin catalog returned HTTP 503."
            or "private upstream detail" in server_error_error
            or len(server_error_requests) != 1
            or server_error_state["state"] != "unavailable"
            or len(server_error_snapshot) != 1
            or server_error_snapshot[0]["freshness"] != "unknown"
        ):
            raise RuntimeError(
                "Jellyfin HTTP 503 leaked provider details, retried, published an "
                "empty catalog, or failed to mark existing rows unknown."
            )

        malformed_page_index = MediaIndex(Path(temp_dir) / "malformed-page.sqlite")
        malformed_page_index.sync("jellyfin", "viewer:fixture", [
            ProviderMediaItem(
                provider="jellyfin", provider_item_id="jf-arrival",
                principal_scope="viewer:fixture", title="Arrival", media_type="movie",
                source_revision="fixture-r1", raw_reference={"Id": "jf-arrival"},
            ),
        ], cursor="fixture-cursor", completed=True, full_scan=True)
        malformed_page_requests = []

        def malformed_page_handler(request):
            malformed_page_requests.append(request_record(request))
            if request.url.path == "/Users/Me":
                return httpx.Response(200, json={"Id": "fixture-user"}, request=request)
            return httpx.Response(
                200,
                content=b'{"Items":[{"Name":"synthetic private upstream detail"}',
                request=request,
            )

        malformed_page_adapter = JellyfinCatalogAdapter(
            "http://127.0.0.1:8096", "fixture-token", "fixture-user",
            transport=httpx.MockTransport(malformed_page_handler),
        )
        try:
            asyncio.run(malformed_page_adapter.sync(malformed_page_index, "viewer:fixture"))
            malformed_page_error = "unexpected-success"
        except JellyfinCatalogError as exc:
            malformed_page_error = str(exc)
        malformed_page_snapshot = catalog_snapshot(malformed_page_index)
        malformed_page_state = malformed_page_index.sync_state("jellyfin", "viewer:fixture")
        if (
            malformed_page_error != "Jellyfin catalog page is not valid JSON."
            or "private upstream detail" in malformed_page_error
            or len(malformed_page_requests) != 2
            or malformed_page_state["state"] != "unavailable"
            or len(malformed_page_snapshot) != 1
            or malformed_page_snapshot[0]["freshness"] != "unknown"
        ):
            raise RuntimeError(
                "Malformed Jellyfin JSON leaked provider data, retried, published "
                "an empty catalog, or failed to preserve the existing row."
            )

        connection_failure_index = MediaIndex(Path(temp_dir) / "connection-failure.sqlite")
        connection_failure_index.sync("jellyfin", "viewer:fixture", [
            ProviderMediaItem(
                provider="jellyfin", provider_item_id="jf-arrival",
                principal_scope="viewer:fixture", title="Arrival", media_type="movie",
                source_revision="fixture-r1", raw_reference={"Id": "jf-arrival"},
            ),
        ], cursor="fixture-cursor", completed=True, full_scan=True)
        connection_failure_requests = []

        def connection_failure_handler(request):
            connection_failure_requests.append(request_record(request))
            raise httpx.ConnectError("synthetic private connection detail", request=request)

        connection_failure_adapter = JellyfinCatalogAdapter(
            "http://127.0.0.1:8096", "fixture-token", "fixture-user",
            transport=httpx.MockTransport(connection_failure_handler),
        )
        try:
            asyncio.run(connection_failure_adapter.sync(connection_failure_index, "viewer:fixture"))
            connection_failure_error = "unexpected-success"
        except JellyfinCatalogError as exc:
            connection_failure_error = str(exc)
        connection_failure_snapshot = catalog_snapshot(connection_failure_index)
        connection_failure_state = connection_failure_index.sync_state("jellyfin", "viewer:fixture")
        if (
            connection_failure_error != "Jellyfin catalog is unavailable."
            or "private connection detail" in connection_failure_error
            or len(connection_failure_requests) != 1
            or connection_failure_state["state"] != "unavailable"
            or len(connection_failure_snapshot) != 1
            or connection_failure_snapshot[0]["freshness"] != "unknown"
        ):
            raise RuntimeError(
                "Jellyfin connection failure leaked transport details, retried, "
                "or failed to preserve the existing row as unknown."
            )

        timeout_index = MediaIndex(Path(temp_dir) / "transport-timeout.sqlite")
        timeout_index.sync("jellyfin", "viewer:fixture", [
            ProviderMediaItem(
                provider="jellyfin", provider_item_id="jf-arrival",
                principal_scope="viewer:fixture", title="Arrival", media_type="movie",
                source_revision="fixture-r1", raw_reference={"Id": "jf-arrival"},
            ),
        ], cursor="fixture-cursor", completed=True, full_scan=True)
        timeout_requests = []

        def timeout_handler(request):
            timeout_requests.append(request_record(request))
            raise httpx.ReadTimeout("synthetic private transport detail", request=request)

        timeout_adapter = JellyfinCatalogAdapter(
            "http://127.0.0.1:8096", "fixture-token", "fixture-user",
            transport=httpx.MockTransport(timeout_handler),
        )
        try:
            asyncio.run(timeout_adapter.sync(timeout_index, "viewer:fixture"))
            timeout_error = "unexpected-success"
        except JellyfinCatalogError as exc:
            timeout_error = str(exc)
        timeout_snapshot = catalog_snapshot(timeout_index)
        timeout_state = timeout_index.sync_state("jellyfin", "viewer:fixture")
        if (
            timeout_error != "Jellyfin catalog is unavailable."
            or "private transport detail" in timeout_error
            or len(timeout_requests) != 1
            or timeout_state["state"] != "unavailable"
            or len(timeout_snapshot) != 1
            or timeout_snapshot[0]["freshness"] != "unknown"
        ):
            raise RuntimeError(
                "Jellyfin transport timeout leaked details, retried, published an "
                "empty catalog, or failed to mark existing rows unknown."
            )

        all_requests = (
            full_requests + delta_requests + partial_requests
            + changed_total_requests + rejected_requests + forbidden_requests
            + rate_limited_requests + server_error_requests
            + malformed_page_requests + connection_failure_requests + timeout_requests
        )
        return {
            "fixture_set": "jellyfin-catalog-sync",
            "all_requests_read_only": all(row["method"] == "GET" for row in all_requests),
            "all_requests_viewer_scoped": all(
                (row["path"] == "/Items" and ("UserId", "fixture-user") in row["query"])
                or row["path"] == "/Users/Me"
                for row in all_requests
            ),
            "cases": [
                {
                    "id": "jellyfin.full-scan-paged-viewer-scope",
                    "provider": "jellyfin", "operation": "read_catalog",
                    "requests": full_requests,
                    "result": {
                        "completed": full_result.completed, "full_scan": full_result.full_scan,
                        "received": full_result.received, "stale_marked": full_result.stale_marked,
                        "catalog": full_snapshot,
                        "other_principal_has_no_rows": not other_principal_rows,
                    },
                },
                {
                    "id": "jellyfin.incremental-overlap-updates-one-item",
                    "provider": "jellyfin", "operation": "read_catalog",
                    "requests": delta_requests,
                    "result": {
                        "completed": delta_result.completed, "full_scan": delta_result.full_scan,
                        "received": delta_result.received, "stale_marked": delta_result.stale_marked,
                        "catalog": delta_snapshot,
                    },
                },
                {
                    "id": "jellyfin.missing-saved-date-fingerprints-metadata-only",
                    "provider": "jellyfin", "operation": "read_catalog_projection",
                    "input": {"DateLastSaved": None, "has_UserData": True},
                    "result": {
                        "revision_is_stable_without_metadata_change":
                            source_revision == changed_progress_revision,
                        "revision_changes_with_metadata":
                            source_revision != changed_metadata_revision,
                    },
                },
                *invalid_year_projections,
                {
                    "id": "jellyfin.failed-partial-snapshot-is-not-published",
                    "provider": "jellyfin", "operation": "read_catalog",
                    "requests": partial_requests,
                    "result": {
                        "error": partial_error,
                        "sync_state": partial_index.sync_state("jellyfin", "viewer:fixture")["state"],
                        "existing_rows": partial_snapshot,
                        "staged_item_published": bool(unpublished_rows),
                    },
                },
                {
                    "id": "jellyfin.changed-page-total-is-not-published",
                    "provider": "jellyfin", "operation": "read_catalog",
                    "requests": changed_total_requests,
                    "result": {
                        "error": changed_total_error,
                        "sync_state": changed_total_index.sync_state(
                            "jellyfin", "viewer:fixture",
                        )["state"],
                        "existing_rows": changed_total_snapshot,
                        "staged_item_published": bool(changed_total_new_rows),
                    },
                },
                {
                    "id": "jellyfin.credential-rejection-preserves-unknown-catalog",
                    "provider": "jellyfin", "operation": "read_catalog",
                    "requests": rejected_requests,
                    "result": {
                        "error": rejected_error,
                        "sync_state": rejected_index.sync_state("jellyfin", "viewer:fixture")["state"],
                        "catalog": rejected_snapshot,
                    },
                },
                {
                    "id": "jellyfin.forbidden-credential-revokes-sync-without-deleting-catalog",
                    "provider": "jellyfin", "operation": "read_catalog",
                    "requests": forbidden_requests,
                    "result": {
                        "error": forbidden_error,
                        "request_count": len(forbidden_requests),
                        "sync_state": forbidden_state["state"],
                        "catalog": forbidden_snapshot,
                    },
                },
                {
                    "id": "jellyfin.rate-limit-does-not-retry-or-publish-empty-catalog",
                    "provider": "jellyfin", "operation": "read_catalog",
                    "requests": rate_limited_requests,
                    "result": {
                        "error": rate_limited_error,
                        "request_count": len(rate_limited_requests),
                        "retry_after_seconds": 120,
                        "sync_state": rate_limited_state["state"],
                        "catalog": rate_limited_snapshot,
                    },
                },
                {
                    "id": "jellyfin.server-error-is-sanitized-and-preserves-unknown-catalog",
                    "provider": "jellyfin", "operation": "read_catalog",
                    "requests": server_error_requests,
                    "result": {
                        "error": server_error_error,
                        "request_count": len(server_error_requests),
                        "sync_state": server_error_state["state"],
                        "catalog": server_error_snapshot,
                    },
                },
                {
                    "id": "jellyfin.malformed-page-is-sanitized-and-preserves-unknown-catalog",
                    "provider": "jellyfin", "operation": "read_catalog",
                    "requests": malformed_page_requests,
                    "result": {
                        "error": malformed_page_error,
                        "request_count": len(malformed_page_requests),
                        "sync_state": malformed_page_state["state"],
                        "catalog": malformed_page_snapshot,
                    },
                },
                {
                    "id": "jellyfin.connection-failure-is-sanitized-and-preserves-unknown-catalog",
                    "provider": "jellyfin", "operation": "read_catalog",
                    "requests": connection_failure_requests,
                    "result": {
                        "error": connection_failure_error,
                        "request_count": len(connection_failure_requests),
                        "sync_state": connection_failure_state["state"],
                        "catalog": connection_failure_snapshot,
                    },
                },
                {
                    "id": "jellyfin.transport-timeout-is-sanitized-and-preserves-unknown-catalog",
                    "provider": "jellyfin", "operation": "read_catalog",
                    "requests": timeout_requests,
                    "result": {
                        "error": timeout_error,
                        "request_count": len(timeout_requests),
                        "sync_state": timeout_state["state"],
                        "catalog": timeout_snapshot,
                    },
                },
            ],
        }


def capture_media_probe() -> dict:
    """Capture sanitized format/probe behavior from a tiny generated sample."""
    sys.path[:0] = [str(REPO), str(CONTROLLER)]
    from datetime import datetime, timedelta

    from controller.routing.ffmpeg_provider import discover_ffmpeg_build
    from controller.gpu_order import (
        ffmpeg_command_uses_nvenc, needs_pci_order, nvenc_child_environment,
        uses_nvenc,
    )
    from controller.routing.probe import (
        ProbeError, probe_av1_rfc6381_codec, probe_local_file, run_bounded_output,
    )

    ffmpeg = shutil.which("ffmpeg")
    ffprobe = shutil.which("ffprobe")
    if not ffmpeg or not ffprobe:
        raise RuntimeError("M0 media-probe capture requires ffmpeg and ffprobe on PATH.")

    with tempfile.TemporaryDirectory(prefix="ozma-media-probe-m0-") as temp_dir:
        root = Path(temp_dir)
        avc_sample = root / "synthetic-avc-aac.mkv"
        av1_sample = root / "synthetic-av1.mkv"
        av1_10bit_sample = root / "synthetic-av1-10bit.mkv"
        subtitle_sample = root / "synthetic-en.srt"
        invalid_sample = root / "not-media.bin"
        invalid_sample.write_bytes(b"sanitized invalid media fixture\n")
        subtitle_sample.write_text(
            "1\n00:00:00,000 --> 00:00:00,500\nSynthetic subtitle fixture\n",
            encoding="utf-8",
        )

        run_bounded_output([
            ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=64x36:rate=2:duration=1",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=1",
            "-i", str(subtitle_sample), "-map", "0:v:0", "-map", "1:a:0", "-map", "2:s:0",
            "-shortest", "-c:v", "libx264", "-threads", "1", "-preset", "ultrafast",
            "-pix_fmt", "yuv420p", "-c:a", "aac", "-metadata:s:a:0", "language=eng",
            "-c:s", "srt", "-metadata:s:s:0", "language=eng", "-disposition:s:0", "forced",
            "-y", str(avc_sample),
        ], timeout_seconds=15)
        run_bounded_output([
            ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=64x36:rate=2:duration=1",
            "-frames:v", "2", "-c:v", "libaom-av1", "-cpu-used", "8", "-crf", "40",
            "-b:v", "0", "-threads", "1", "-y", str(av1_sample),
        ], timeout_seconds=30)
        run_bounded_output([
            ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=64x36:rate=2:duration=1",
            "-frames:v", "2", "-c:v", "libaom-av1", "-cpu-used", "8", "-crf", "40",
            "-pix_fmt", "yuv420p10le", "-b:v", "0", "-threads", "1", "-y",
            str(av1_10bit_sample),
        ], timeout_seconds=30)

        fixed_now = datetime(2026, 12, 15, tzinfo=timezone.utc)
        presentation = probe_local_file(
            avc_sample, ffprobe=ffprobe, now=fixed_now,
            evidence_ttl=timedelta(hours=24),
        ).to_dict()
        presentation["source_revision"] = "<source-revision>"
        av1_10bit_presentation = probe_local_file(
            av1_10bit_sample, ffprobe=ffprobe, now=fixed_now,
            evidence_ttl=timedelta(hours=24),
        ).to_dict()
        av1_10bit_presentation["source_revision"] = "<source-revision>"
        codec = probe_av1_rfc6381_codec(av1_sample)
        codec_10bit = probe_av1_rfc6381_codec(av1_10bit_sample)

        def bounded_case(case_id, description, args, *, timeout=2, limit=256):
            try:
                output = run_bounded_output(
                    args, timeout_seconds=timeout, max_output_bytes=limit,
                )
                result = {"status": "ok", "output": output.decode("utf-8", errors="replace")}
            except ProbeError as exc:
                result = {"status": "error", "error": str(exc)}
            return {
                "id": case_id,
                "input": description,
                "timeout_seconds": timeout,
                "max_output_bytes": limit,
                "result": result,
            }

        bounded = [
            bounded_case(
                "probe.bounded-success", "emit a short UTF-8 line",
                [sys.executable, "-c", "print('bounded-ok')"],
            ),
            bounded_case(
                "probe.bounded-nonzero-exit", "exit with status 7",
                [sys.executable, "-c", "raise SystemExit(7)"],
            ),
            bounded_case(
                "probe.bounded-timeout", "sleep beyond the deadline",
                [sys.executable, "-c", "import time; time.sleep(2)"], timeout=0.05,
            ),
            bounded_case(
                "probe.bounded-output-limit", "emit more than 64 bytes",
                [sys.executable, "-c", "print('x' * 256)"], limit=64,
            ),
        ]

        def probe_failure(case_id, sample):
            try:
                probe_local_file(sample, ffprobe=ffprobe, now=fixed_now)
                result = {"status": "unexpected-success"}
            except ProbeError as exc:
                result = {"status": "error", "error": str(exc)}
            return {"id": case_id, "result": result}

        inventory = discover_ffmpeg_build(ffmpeg=ffmpeg, ffprobe=ffprobe)
        repeated_inventory = discover_ffmpeg_build(ffmpeg=ffmpeg, ffprobe=ffprobe)
        av1_inventory_consistent = (
            ("libaom-av1" in inventory.encoders) == (codec is not None)
        )
        if codec is None or not av1_inventory_consistent:
            raise RuntimeError("AV1 probing and FFmpeg encoder inventory disagree.")
        inventory_summary = {
            "version": inventory.version,
            "configuration_count": len(inventory.configuration),
            "encoder_count": len(inventory.encoders),
            "decoder_count": len(inventory.decoders),
            "filter_count": len(inventory.filters),
            "listed_examples": {
                "h264_encoder": "libx264" in inventory.encoders,
                "av1_encoder": "libaom-av1" in inventory.encoders,
                "scale_filter": "scale" in inventory.filters,
            },
            "av1_inventory_consistent_with_successful_probe": av1_inventory_consistent,
            "revision_shape_valid": bool(re.fullmatch(
                re.escape(inventory.version) + r"\+[0-9a-f]{16}", inventory.revision,
            )),
            "execution_instance_id_is_build_bound": (
                inventory.execution_instance_id
                == f"ffmpeg:{inventory.ffmpeg_path}:{inventory.revision}"
            ),
            "revision_stable_on_repeat": inventory.revision == repeated_inventory.revision,
        }

        def gpu_order_case(case_id, encoder, command):
            source_environment = {
                "CUDA_DEVICE_ORDER": "FASTEST_FIRST",
                "CUDA_VISIBLE_DEVICES": "GPU-fixture",
            }
            source_environment_before = dict(source_environment)
            child_environment = nvenc_child_environment(
                encoder, command=command, environ=source_environment,
            )
            return {
                "id": case_id,
                "encoder": encoder,
                "command": command,
                "uses_nvenc": uses_nvenc(encoder),
                "command_uses_nvenc": ffmpeg_command_uses_nvenc(command or ()),
                "needs_pci_order": needs_pci_order(encoder, command=command),
                "source_environment": source_environment,
                "child_environment": child_environment,
                "parent_environment_unchanged": source_environment == source_environment_before,
            }

        gpu_order_cases = [
            gpu_order_case("gpu-order.encoder-selection", "h264_nvenc", None),
            gpu_order_case(
                "gpu-order.command-selection", None,
                ["ffmpeg", "-i", "fixture.mkv", "-codec:v", "hevc_NVENC", "out.mkv"],
            ),
            gpu_order_case(
                "gpu-order.software-encoder", "libx264",
                ["ffmpeg", "-i", "fixture.mkv", "-c:v", "libx264", "out.mkv"],
            ),
        ]

        return {
            "fixture_set": "media-probe-and-build-inventory",
            "sample": {
                "generated": True,
                "source": "FFmpeg lavfi testsrc2 and sine",
                "avc_aac_presentation": presentation,
                "av1_10bit_presentation": av1_10bit_presentation,
                "av1_rfc6381_codec": codec,
                "av1_10bit_rfc6381_codec": codec_10bit,
            },
            "failures": [
                probe_failure("probe.invalid-media", invalid_sample),
                probe_failure("probe.missing-file", root / "missing.mkv"),
            ],
            "bounded_output": bounded,
            "ffmpeg_build_inventory": inventory_summary,
            "gpu_order": {
                "api": "controller.gpu_order",
                "cases": gpu_order_cases,
            },
        }


def capture_durable_index_reopen() -> dict:
    """Record durable catalog and cursor state across an index reopen."""
    sys.path[:0] = [str(REPO), str(CONTROLLER)]
    from datetime import datetime, timezone

    from controller.media_index import MediaIndex, ProviderMediaItem

    with tempfile.TemporaryDirectory(prefix="ozma-media-index-m0-") as temp_dir:
        database = Path(temp_dir) / "catalog.sqlite"
        checked_at = datetime(2026, 12, 15, 12, tzinfo=timezone.utc)
        item = ProviderMediaItem(
            provider="jellyfin",
            provider_item_id="item-example-42",
            principal_scope="viewer:fixture",
            title="Sintel",
            media_type="movie",
            source_revision="fixture-revision-1",
            raw_reference={"Name": "Sintel", "ProductionYear": 2010},
            release_year=2010,
            provider_ids={"tmdb": "45745"},
            observed_at=checked_at.isoformat(),
        )
        index = MediaIndex(database)
        sync_result = index.sync(
            "jellyfin", "viewer:fixture", [item], cursor="cursor-fixture-1",
            completed=True, full_scan=True, checked_at=checked_at,
        )

        def snapshot(current: MediaIndex) -> dict:
            page = current.search_page(
                "viewer:fixture", "Sintel", provider="jellyfin", limit=10, mode="prefix",
            )
            return {
                "sync_state": current.sync_state("jellyfin", "viewer:fixture"),
                "catalog_snapshot_revision": page.snapshot_revision,
                "catalog_rows": list(page.items),
                "next_cursor_present": page.next_cursor is not None,
            }

        before_restart = snapshot(index)
        del index
        reopened = MediaIndex(database)
        after_restart = snapshot(reopened)
        state_survived_reopen = before_restart == after_restart
        if not state_survived_reopen:
            raise RuntimeError("Media catalog state changed across an index reopen.")

        return {
            "fixture_set": "durable-media-index-reopen",
            "input": {
                "provider": "jellyfin",
                "principal_scope": "viewer:fixture",
                "completed_full_scan": True,
                "cursor": "cursor-fixture-1",
                "record_count": 1,
            },
            "sync_result": {
                "received": sync_result.received,
                "stale_marked": sync_result.stale_marked,
                "completed": sync_result.completed,
                "full_scan": sync_result.full_scan,
                "checked_at": sync_result.checked_at,
            },
            "before_restart": before_restart,
            "after_restart": after_restart,
            "state_survived_reopen": state_survived_reopen,
        }


def capture_durable_acquisition_recovery() -> dict:
    """Capture idempotent acquisition state across process/index reopen."""
    sys.path[:0] = [str(REPO), str(CONTROLLER)]
    from datetime import datetime, timedelta, timezone

    from controller.media_acquisition import AcquisitionRecord, AcquisitionState
    from controller.media_index import MediaIndex

    with tempfile.TemporaryDirectory(prefix="ozma-media-acquisition-m0-") as temp_dir:
        database = Path(temp_dir) / "media.sqlite"
        now = datetime(2026, 12, 15, 13, tzinfo=timezone.utc)
        record = AcquisitionRecord(
            acquisition_id="acquisition-fixture-42",
            idempotency_key="fixture-work-tmdb-45745",
            principal_scope="viewer:fixture",
            work_id="movie:tmdb:45745",
            provider="seerr",
            state=AcquisitionState.submitting,
            created_at=now,
            updated_at=now,
        )
        index = MediaIndex(database)
        begun, created = index.begin_acquisition(record)
        begin_request = {
            key: value for key, value in record.to_dict().items()
            if key != "principal_scope"
        }
        rpc_vectors = [{
            "id": "media.acquisitions.begin-created",
            "method": "media.acquisitions.begin",
            "request": begin_request,
            "response": {"record": begun.to_dict(), "created": created},
            "principal_scope_context": record.principal_scope,
        }]
        accepted_at = now + timedelta(seconds=1)
        accepted = index.transition_acquisition(
            record.acquisition_id, record.principal_scope, AcquisitionState.accepted,
            provider_request_id="seerr-request-42",
            evidence="Seerr status readback confirms the request.",
            at=accepted_at,
        )
        rpc_vectors.append({
            "id": "media.acquisitions.transition-accepted",
            "method": "media.acquisitions.transition",
            "request": {
                "acquisition_id": record.acquisition_id,
                "state": "accepted",
                "provider_request_id": "seerr-request-42",
                "evidence": "Seerr status readback confirms the request.",
                "at": accepted_at.isoformat(),
            },
            "response": accepted.to_dict(),
            "principal_scope_context": record.principal_scope,
        })
        del index

        reopened = MediaIndex(database)
        recovered = reopened.list_acquisitions(
            "viewer:fixture", work_id="movie:tmdb:45745",
        )
        rpc_vectors.append({
            "id": "media.acquisitions.list-scoped-work",
            "method": "media.acquisitions.list",
            "request": {"work_id": "movie:tmdb:45745", "limit": 100},
            "response": [item.to_dict() for item in recovered],
            "principal_scope_context": "viewer:fixture",
        })
        duplicate, duplicate_created = reopened.begin_acquisition(record)
        rpc_vectors.append({
            "id": "media.acquisitions.begin-idempotent-replay",
            "method": "media.acquisitions.begin",
            "request": begin_request,
            "response": {"record": duplicate.to_dict(), "created": duplicate_created},
            "principal_scope_context": record.principal_scope,
        })
        queued_at = now + timedelta(seconds=2)
        queue = reopened.transition_acquisition(
            record.acquisition_id, record.principal_scope, AcquisitionState.queued,
            evidence="Radarr returned one matching queue row.",
            at=queued_at,
        )
        rpc_vectors.append({
            "id": "media.acquisitions.transition-queued",
            "method": "media.acquisitions.transition",
            "request": {
                "acquisition_id": record.acquisition_id,
                "state": "queued",
                "evidence": "Radarr returned one matching queue row.",
                "at": queued_at.isoformat(),
            },
            "response": queue.to_dict(),
            "principal_scope_context": record.principal_scope,
        })
        del reopened

        after_queue_restart = MediaIndex(database)
        imported = after_queue_restart.transition_acquisition(
            record.acquisition_id, record.principal_scope, AcquisitionState.imported,
            evidence="Jellyfin scoped catalog observed the imported work.",
            at=now + timedelta(seconds=3),
        )
        playable = after_queue_restart.transition_acquisition(
            record.acquisition_id, record.principal_scope, AcquisitionState.playable,
            evidence="Receiver readback confirmed advancing playback.",
            at=now + timedelta(seconds=4),
        )
        rpc_vectors.extend([
            {
                "id": "media.acquisitions.transition-imported",
                "method": "media.acquisitions.transition",
                "request": {
                    "acquisition_id": record.acquisition_id,
                    "state": "imported",
                    "evidence": "Jellyfin scoped catalog observed the imported work.",
                    "at": (now + timedelta(seconds=3)).isoformat(),
                },
                "response": imported.to_dict(),
                "principal_scope_context": record.principal_scope,
            },
            {
                "id": "media.acquisitions.transition-playable",
                "method": "media.acquisitions.transition",
                "request": {
                    "acquisition_id": record.acquisition_id,
                    "state": "playable",
                    "evidence": "Receiver readback confirmed advancing playback.",
                    "at": (now + timedelta(seconds=4)).isoformat(),
                },
                "response": playable.to_dict(),
                "principal_scope_context": record.principal_scope,
            },
        ])
        del after_queue_restart

        final_index = MediaIndex(database)
        final_records = final_index.list_acquisitions(
            "viewer:fixture", work_id="movie:tmdb:45745",
        )
        other_scope_records = final_index.list_acquisitions("viewer:other")
        rpc_vectors.extend([
            {
                "id": "media.acquisitions.list-current-work",
                "method": "media.acquisitions.list",
                "request": {"work_id": "movie:tmdb:45745", "limit": 100},
                "response": [item.to_dict() for item in final_records],
                "principal_scope_context": "viewer:fixture",
            },
            {
                "id": "media.acquisitions.list-other-principal-empty",
                "method": "media.acquisitions.list",
                "request": {"limit": 100},
                "response": [item.to_dict() for item in other_scope_records],
                "principal_scope_context": "viewer:other",
            },
        ])
        return {
            "fixture_set": "durable-acquisition-recovery",
            "rpc_vectors": rpc_vectors,
            "submission": {
                "created": created,
                "duplicate_created": duplicate_created,
                "duplicate_state": duplicate.state.value,
                "provider_request_id": duplicate.provider_request_id,
                "provider_write_count": 1,
            },
            "after_acceptance_restart": [item.to_dict() for item in recovered],
            "after_queue_restart": queue.to_dict(),
            "intermediate_states": [
                accepted.state.value, queue.state.value, imported.state.value, playable.state.value,
            ],
            "after_completion_restart": [item.to_dict() for item in final_records],
            "other_scope_record_count": len(other_scope_records),
            "state_survived_restarts": (
                len(recovered) == 1
                and recovered[0] == accepted
                and queue.state == AcquisitionState.queued
                and [item.state for item in final_records] == [AcquisitionState.playable]
                and not other_scope_records
            ),
        }


def capture_hls_package() -> dict:
    """Capture one synthetic successful HLS package through the real packager."""
    sys.path[:0] = [str(REPO), str(CONTROLLER)]
    from controller.routing.ffmpeg_provider import discover_ffmpeg_build
    from controller.routing.probe import run_bounded_output
    from controller.media_hls import package_hls_vod, remove_hls_package

    ffmpeg = shutil.which("ffmpeg")
    ffprobe = shutil.which("ffprobe")
    if not ffmpeg or not ffprobe:
        raise RuntimeError("M0 HLS capture requires ffmpeg and ffprobe on PATH.")

    with tempfile.TemporaryDirectory(prefix="ozma-media-hls-m0-") as temp_dir:
        root = Path(temp_dir)
        source = root / "synthetic-source.mkv"
        staging = root / "packages"
        staging.mkdir(mode=0o700)
        run_bounded_output([
            ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=2:duration=2",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=2",
            "-shortest", "-c:v", "libx264", "-threads", "1", "-preset", "ultrafast",
            "-pix_fmt", "yuv420p", "-c:a", "aac", "-y", str(source),
        ], timeout_seconds=15)
        source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
        package = package_hls_vod(
            source,
            expected_source_sha256=source_hash,
            source_revision="fixture-source-revision-1",
            staging_root=staging,
            segment_seconds=2,
            maximum_variants=1,
            maximum_output_bytes=64 * 1024**2,
            minimum_free_bytes=0,
            timeout_seconds=60,
            build=discover_ffmpeg_build(ffmpeg=ffmpeg, ffprobe=ffprobe),
            package_id="c" * 32,
            video_encoder="libx264",
        )
        # Capture the durable session boundary separately from the packager:
        # a published package is discoverable after an index reopen only for
        # the principal that owns its active playback grant.
        from controller.delivery_offers import (
            DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant,
            OfferReadiness,
        )
        from controller.media_index import MediaIndex, ProviderMediaItem

        now = datetime.now(timezone.utc)
        source_path = root / "synthetic-source.mkv"
        source_digest = hashlib.sha256(source_path.read_bytes()).hexdigest()
        package_path_digest = hashlib.sha256(str(package.root.resolve()).encode()).hexdigest()
        principal_scope = "viewer:m0-hls"
        provider_item_id = "m0-hls-item"
        source_revision = "m0-hls-revision-1"
        index_path = root / "media-index.sqlite"
        index = MediaIndex(index_path)
        index.sync("ozma-local", principal_scope, [
            ProviderMediaItem(
                "ozma-local", provider_item_id, principal_scope, "Synthetic HLS",
                "movie", source_revision, {"Name": "Synthetic HLS"},
            ),
        ], completed=True, cursor="m0-hls-cursor")
        catalog_item = index.get_catalog_item(principal_scope, "ozma-local", provider_item_id)
        evidence = OfferEvidence(
            kind=OfferEvidenceKind.destination_readback,
            source_revision=source_revision,
            observed_at=now,
            reference="sanitized-m0-hls-source",
            provider_item_id=provider_item_id,
            content_sha256=source_digest,
            destination_path_sha256=package_path_digest,
        )
        offer = DeliveryOffer(
            offer_id="m0-hls-offer",
            work_id=catalog_item["media_identity"]["work_id"],
            edition_id=catalog_item["media_identity"]["edition_id"],
            rendition_id="source",
            provider="ozma-local",
            provider_item_id=provider_item_id,
            principal_scope=principal_scope,
            source_revision=source_revision,
            readiness=OfferReadiness.ready,
            observed_at=now,
            width=320,
            height=240,
            video_codec="h264",
            verified_readiness_evidence=evidence,
        )
        grant = OfferGrant(
            grant_id="m0-hls-grant",
            offer_id=offer.offer_id,
            principal_scope=principal_scope,
            permissions=frozenset({"playback.read"}),
        )
        index.put_delivery_offer(offer)
        index.put_offer_grant(grant)
        session_id = "d" * 32
        expires_at = now + timedelta(hours=1)
        index.reserve_hls_session(
            session_id, principal_scope, offer.offer_id, grant.grant_id,
            package.root, expires_at=expires_at, reserved_bytes=64 * 1024**2,
            at=now,
        )
        published = index.publish_hls_session(
            session_id, total_bytes=package.total_bytes,
            audio_stream_index=package.audio_stream_index,
        )
        reopened = MediaIndex(index_path).get_hls_session(
            session_id, principal_scope, at=now + timedelta(seconds=1),
        )
        cross_scope = MediaIndex(index_path).get_hls_session(
            session_id, "viewer:other", at=now + timedelta(seconds=1),
        )
        abandoned_id = "e" * 32
        abandoned_root = staging / abandoned_id
        abandoned_stage = staging / f".building-{abandoned_id}"
        abandoned_stage.mkdir(mode=0o700)
        abandoned_at = now - timedelta(minutes=31)
        index.reserve_hls_session(
            abandoned_id, principal_scope, offer.offer_id, grant.grant_id,
            abandoned_root, expires_at=now + timedelta(hours=2),
            reserved_bytes=64 * 1024**2, at=abandoned_at,
            maximum_scope_sessions=4, maximum_global_sessions=8,
        )
        expired_id = "f" * 32
        expired_root = staging / expired_id
        expired_root.mkdir(mode=0o700)
        (expired_root / "manifest").write_text("expired fixture package")
        expired_at = now - timedelta(seconds=1)
        index.reserve_hls_session(
            expired_id, principal_scope, offer.offer_id, grant.grant_id,
            expired_root, expires_at=expired_at, reserved_bytes=64 * 1024**2,
            at=now - timedelta(seconds=2),
            maximum_scope_sessions=4, maximum_global_sessions=8,
        )

        # Exercise the actual FastAPI startup hook against the persisted index
        # and configured private package root. Its cleanup must remove both the
        # abandoned build and expired ready package before serving requests.
        from fastapi.testclient import TestClient
        from controller.api import build_app
        from controller.auth import AuthConfig
        from controller.scenarios import ScenarioManager
        from controller.state import AppState
        from controller.stream import StreamManager

        state = AppState(node_token_store_path=root / "node_tokens.json")
        app = build_app(
            state, ScenarioManager(root / "startup-scenarios.json", state),
            streams=StreamManager(state, static_dir=root / "startup-streams"),
            auth_config=AuthConfig(enabled=False),
        )
        saved_media_env = {
            key: value for key, value in os.environ.items()
            if key.startswith(ISOLATED_ENV_PREFIXES)
        }
        for key in saved_media_env:
            os.environ.pop(key, None)
        os.environ["OZMA_MEDIA_INDEX_PATH"] = str(index_path)
        os.environ["OZMA_MEDIA_PRINCIPAL_SCOPE"] = principal_scope
        os.environ["OZMA_MEDIA_PRINCIPAL_USER_ID"] = "fixture-viewer"
        os.environ["OZMA_MEDIA_SOURCE_ROOTS"] = json.dumps([str(root)])
        os.environ["OZMA_MEDIA_HLS_ROOT"] = str(staging)
        try:
            with TestClient(app, raise_server_exceptions=False):
                startup_index = app.state.media_index
                abandoned_metadata_removed = startup_index.get_hls_session(
                    abandoned_id, principal_scope, at=now,
                ) is None
                expired_metadata_removed = startup_index.get_hls_session(
                    expired_id, principal_scope, at=expired_at - timedelta(seconds=1),
                ) is None
        finally:
            for key in tuple(os.environ):
                if key.startswith(ISOLATED_ENV_PREFIXES):
                    os.environ.pop(key, None)
            os.environ.update(saved_media_env)
        abandoned_files_removed = not abandoned_root.exists() and not abandoned_stage.exists()
        expired_package_removed = not expired_root.exists()
        variant = package.variants[0]
        variant_playlist = variant.playlist.read_text(encoding="utf-8").splitlines()
        segment_files = sorted(variant.playlist.parent.glob("segment_*.ts"))
        segment_sizes = [path.stat().st_size for path in segment_files]
        master_playlist = package.master_playlist.read_text(encoding="utf-8").splitlines()
        safe_tree = all(
            not path.is_symlink() and not (path.stat().st_mode & 0o077)
            for path in package.root.rglob("*")
        )
        package_published_before_cleanup = package.root.is_dir()
        expired_paths = index.cleanup_hls_sessions(at=expires_at + timedelta(seconds=1))
        ready_session_expired = (
            package.root in expired_paths
            and MediaIndex(index_path).get_hls_session(
                session_id, principal_scope, at=expires_at + timedelta(seconds=1),
            ) is None
        )
        ready_package_removed = any(
            remove_hls_package(staging, path) for path in expired_paths
            if path == package.root
        ) and not package.root.exists()
        if not all((
            abandoned_metadata_removed, abandoned_files_removed,
            reopened is not None, package_published_before_cleanup,
            expired_metadata_removed, expired_package_removed,
            ready_session_expired, ready_package_removed,
        )):
            raise RuntimeError("HLS session restart/expiry cleanup qualification failed.")
        return {
            "fixture_set": "synthetic-successful-hls-vod",
            "input": {
                "width": 320,
                "height": 240,
                "duration_seconds": 2,
                "video_codec": "h264",
                "audio_codec": "aac",
                "encoder": "libx264",
                "segment_seconds": 2,
                "maximum_variants": 1,
            },
            "package": {
                "published": package_published_before_cleanup,
                "source_sha256_verified": package.source_sha256 == source_hash,
                "source_revision": package.source_revision,
                "ffmpeg_revision": package.ffmpeg_revision,
                "duration_seconds": package.duration_seconds,
                "segment_seconds": package.segment_seconds,
                "total_bytes": package.total_bytes,
                "master_playlist": master_playlist,
                "variant_playlist": variant_playlist,
                "variant": {
                    "name": variant.name,
                    "target_height": variant.target_height,
                    "audio_stream_index": package.audio_stream_index,
                    "audio_language": package.audio_language,
                    "segment_count": variant.segment_count,
                    "segment_durations": list(variant.segment_durations),
                    "segment_sizes": segment_sizes,
                },
                "private_published_tree": safe_tree,
            },
            "durable_session": {
                "reserved_and_published": published.session_id == session_id,
                "state_after_index_reopen": "ready" if reopened else "missing",
                "grant_id_after_reopen": reopened.grant_id if reopened else None,
                "offer_id_after_reopen": reopened.offer.offer_id if reopened else None,
                "package_bytes_after_reopen": reopened.total_bytes if reopened else None,
                "cross_principal_read_denied": cross_scope is None,
                "media_bytes_persisted_in_index": False,
            },
            "restart_cleanup": {
                "abandoned_build_removed_after_30_minutes": (
                    abandoned_metadata_removed and abandoned_files_removed
                ),
                "ready_session_survived_reopen_before_expiry": reopened is not None,
                "expired_session_and_package_removed_at_startup": (
                    expired_metadata_removed and expired_package_removed
                ),
                "ready_session_expired_and_package_removed": (
                    ready_session_expired and ready_package_removed
                ),
                "cleanup_triggers": ["API startup", "next HLS create"],
                "path_rebind_survives": False,
            },
        }


def render() -> dict[str, str]:
    ownership = json.loads((REPO / "docs/controller-migration/ownership-map.json").read_text())
    inventory_hash = ownership["inventory"]["controller_inventory_sha256"]
    compat = sorted(
        ({"method": row["method"].upper(), "path": row["path"], "handler": row["handler"], "location": row["location"]}
         for row in ownership["handlers_not_in_openapi"] if row.get("owner") == "media"),
        key=lambda row: (row["path"], row["method"], row["handler"]),
    )
    a3_routes = sorted(
        ({"path": path, "methods": sorted(row.get("methods", [])), "location": row.get("location"), "spec": row.get("spec")}
         for path, row in ownership["paths"].items() if row.get("owner") == "media"),
        key=lambda row: row["path"],
    )
    catalog_doc = {"schema": "org.ozma.controller-migration.media-m0-fixtures/1", "controller_inventory_sha256": inventory_hash, **capture_catalog()}
    credential_context_vectors = _credential_context_vectors(catalog_doc)
    decision_doc = {"schema": "org.ozma.controller-migration.media-m0-fixtures/1", "controller_inventory_sha256": inventory_hash, **capture_decisions()}
    recovery_doc = {"schema": "org.ozma.controller-migration.media-m0-fixtures/1", "controller_inventory_sha256": inventory_hash, **capture_request_recovery()}
    radarr_doc = {"schema": "org.ozma.controller-migration.media-m0-fixtures/1", "controller_inventory_sha256": inventory_hash, **capture_radarr_queue()}
    seerr_feed_doc = {"schema": "org.ozma.controller-migration.media-m0-fixtures/1", "controller_inventory_sha256": inventory_hash, **capture_seerr_feed()}
    media_provider_rpc_doc = {"schema": "org.ozma.controller-migration.media-m0-fixtures/1", "controller_inventory_sha256": inventory_hash, **capture_media_provider_methods()}
    jellyfin_sync_doc = {"schema": "org.ozma.controller-migration.media-m0-fixtures/1", "controller_inventory_sha256": inventory_hash, **capture_jellyfin_catalog_sync()}
    probe_doc = {"schema": "org.ozma.controller-migration.media-m0-fixtures/1", "controller_inventory_sha256": inventory_hash, **capture_media_probe()}
    durability_doc = {"schema": "org.ozma.controller-migration.media-m0-fixtures/1", "controller_inventory_sha256": inventory_hash, **capture_durable_index_reopen()}
    acquisition_doc = {"schema": "org.ozma.controller-migration.media-m0-fixtures/1", "controller_inventory_sha256": inventory_hash, **capture_durable_acquisition_recovery()}
    hls_doc = {"schema": "org.ozma.controller-migration.media-m0-fixtures/1", "controller_inventory_sha256": inventory_hash, **capture_hls_package()}
    route_fixtures = {}
    for case in catalog_doc["cases"]:
        route = case.get("route")
        if route:
            route_fixtures.setdefault(route, []).append(case["id"])
    a3_coverage = []
    for row in a3_routes:
        for method in row["methods"]:
            route = f"{method.upper()} {row['path']}"
            refs = route_fixtures.get(route, [])
            a3_coverage.append({
                "method": method.upper(), "path": row["path"],
                "status": "captured" if refs else "pending",
                "fixtures": refs,
            })
    compat_coverage = []
    for row in compat:
        route = f"{row['method']} {row['path']}"
        refs = route_fixtures.get(route, [])
        compat_coverage.append({
            **row, "status": "captured" if refs else "pending", "fixtures": refs,
        })
    from controller.jellyfin_compat import JellyfinCompatibilityRuntime
    auth_examples = {
        "asset_path": "master.m3u8",
        "hls_session_id": "a" * 32,
        "image_index": "0",
        "image_type": "Primary",
        "item_id": "00000000-0000-4000-8000-000000000001",
        "play_session_id": "00000000-0000-4000-8000-000000000002",
        "preference_id": "usersettings",
        "user_id": "00000000-0000-4000-8000-000000000003",
    }
    auth_dispatch_entries = []
    for row in compat:
        representative_path = re.sub(
            r"\{([^}:]+)(?::[^}]+)?\}",
            lambda match: auth_examples[match.group(1)], row["path"],
        )
        if JellyfinCompatibilityRuntime.is_public_path(representative_path):
            dispatch = "public"
        elif JellyfinCompatibilityRuntime.is_protected_path(representative_path):
            dispatch = "mediabrowser-token"
        else:
            dispatch = "controller-auth-fallback"
        auth_dispatch_entries.append({
            "method": row["method"], "path": row["path"],
            "representative_path": representative_path, "dispatch": dispatch,
        })
    auth_dispatch_counts = {
        dispatch: sum(row["dispatch"] == dispatch for row in auth_dispatch_entries)
        for dispatch in ("public", "mediabrowser-token", "controller-auth-fallback")
    }
    dynamic_fallbacks = [
        case for case in catalog_doc["cases"]
        if case["id"].startswith("compat.dynamic-")
        or case["id"].startswith("compat.wireguard-fallthrough-dynamic-")
    ]
    protected_invalid_token_fallbacks = [
        case for case in catalog_doc["cases"]
        if case["id"].startswith("compat.protected-invalid-token-denied-")
        or case["id"].startswith("compat.protected-invalid-token-x-emby-denied-")
        or case["id"].startswith("compat.protected-invalid-token-authorization-denied-")
    ]
    malformed_user_query_fallbacks = [
        case for case in catalog_doc["cases"]
        if case["id"].startswith("compat.malformed-user-query-")
    ]
    malformed_user_body_fallbacks = [
        case for case in catalog_doc["cases"]
        if ".playback-info-user-id-" in case["id"]
    ]

    def auth_route_key(case: dict) -> str:
        # FastAPI's path converter appears in the runtime route text but not in
        # the A3/inventory route template used by the coverage table.
        return case["route"].replace("{asset_path:path}", "{asset_path}")

    expected_user_id_value_classes = {
        "non-uuid", "invalid-version", "invalid-variant", "nonhex", "unknown-uuid",
    }
    user_query_probe_contexts = {}
    user_query_routes_by_index = {}
    for case in malformed_user_query_fallbacks:
        match = re.fullmatch(
            r"compat\.malformed-user-query-(x-emby|authorization)-(\d{2})-(.+)",
            case["id"],
        )
        if match is None:
            raise RuntimeError(f"Malformed user-query fixture has an unexpected ID: {case['id']}")
        credential, route_index, value_class = match.groups()
        if value_class not in expected_user_id_value_classes:
            raise RuntimeError(f"Malformed user-query fixture has an unexpected value class: {case['id']}")
        index = int(route_index)
        previous_route = user_query_routes_by_index.setdefault(index, auth_route_key(case))
        if previous_route != auth_route_key(case):
            raise RuntimeError(f"Malformed user-query route index {route_index} maps to multiple routes")
        user_query_probe_contexts.setdefault((index, value_class), set()).add(credential)
    expected_query_probe_keys = {
        (index, value_class)
        for index in range(22)
        for value_class in expected_user_id_value_classes
    }
    observed_query_probe_keys = set(user_query_probe_contexts)
    incomplete_query_probes = {
        key: sorted({"x-emby", "authorization"} - contexts)
        for key, contexts in user_query_probe_contexts.items()
        if contexts != {"x-emby", "authorization"}
    }
    if (
        len(malformed_user_query_fallbacks) != 220
        or set(user_query_routes_by_index) != set(range(22))
        or observed_query_probe_keys != expected_query_probe_keys
        or incomplete_query_probes
        or any(case["response"]["status"] not in {400, 403, 404, 422}
               for case in malformed_user_query_fallbacks)
    ):
        raise RuntimeError(
            "Malformed user-query matrix must cover 22 routes × 5 value classes × 2 credentials: "
            f"cases={len(malformed_user_query_fallbacks)}, "
            f"route_indexes={sorted(user_query_routes_by_index)}, "
            f"missing={sorted(expected_query_probe_keys - observed_query_probe_keys)}, "
            f"unexpected={sorted(observed_query_probe_keys - expected_query_probe_keys)}, "
            f"incomplete_contexts={incomplete_query_probes}"
        )
    user_body_contexts = {}
    user_body_routes = set()
    for case in malformed_user_body_fallbacks:
        case_id = case["id"].removeprefix("compat.")
        alias = "emby" if case_id.startswith("emby.") else "canonical"
        if alias == "emby":
            case_id = case_id.removeprefix("emby.")
        credential = "authorization" if case_id.startswith("authorization.") else "x-emby"
        if credential == "authorization":
            case_id = case_id.removeprefix("authorization.")
        match = re.fullmatch(r"playback-info-user-id-(.+)-denied", case_id)
        if match is None or match.group(1) not in expected_user_id_value_classes:
            raise RuntimeError(f"Malformed PlaybackInfo UserId fixture has an unexpected ID: {case['id']}")
        value_class = match.group(1)
        user_body_routes.add(auth_route_key(case))
        user_body_contexts.setdefault((alias, value_class), set()).add(credential)
    expected_body_probe_keys = {
        (alias, value_class)
        for alias in ("canonical", "emby")
        for value_class in expected_user_id_value_classes
    }
    if (
        len(malformed_user_body_fallbacks) != 20
        or len(user_body_routes) != 2
        or set(user_body_contexts) != expected_body_probe_keys
        or any(contexts != {"x-emby", "authorization"}
               for contexts in user_body_contexts.values())
        or any(case["response"]["status"] != 404 for case in malformed_user_body_fallbacks)
    ):
        raise RuntimeError(
            "PlaybackInfo malformed UserId matrix must cover 2 aliases × 5 value classes × 2 credentials"
        )
    malformed_playback_body_shapes = [
        case for case in catalog_doc["cases"]
        if ".playback-info-body-" in case["id"]
    ]
    playback_boolean_shape_cases = [
        case for case in catalog_doc["cases"]
        if ".playback-info-boolean-" in case["id"]
    ]
    playback_profile_shape_cases = [
        case for case in catalog_doc["cases"]
        if ".playback-info-profile-" in case["id"]
    ]
    expected_playback_contexts = {
        (alias, credential)
        for alias in ("canonical", "emby")
        for credential in ("x-emby", "authorization")
    }

    def playback_shape_key(case: dict, category: str) -> tuple[str, str, str]:
        case_id = case["id"].removeprefix("compat.")
        alias = "emby" if case_id.startswith("emby.") else "canonical"
        if alias == "emby":
            case_id = case_id.removeprefix("emby.")
        credential = "authorization" if case_id.startswith("authorization.") else "x-emby"
        if credential == "authorization":
            case_id = case_id.removeprefix("authorization.")
        prefix = f"playback-info-{category}-"
        if not case_id.startswith(prefix):
            raise RuntimeError(f"PlaybackInfo fixture has an unexpected ID: {case['id']}")
        shape = case_id.removeprefix(prefix)
        if category == "body":
            shape = shape.removesuffix("-rejected")
        return alias, credential, shape

    expected_playback_body_shapes = {
        "missing-device-profile", "device-profile-list", "device-profile-string",
        "enable-direct-play-list", "enable-transcoding-object",
    }
    expected_playback_boolean_shapes = {
        "direct-play-zero-coerces-false", "direct-play-string-false-coerces-false",
        "transcoding-zero-coerces-false", "transcoding-string-false-coerces-false",
        "direct-play-null-rejected", "direct-play-list-rejected", "direct-play-object-rejected",
        "transcoding-null-rejected", "transcoding-list-rejected", "transcoding-object-rejected",
    }
    expected_playback_profile_shapes = {
        "direct-play-profiles-string", "direct-play-profile-string",
        "direct-play-profile-empty-object", "codec-profiles-string",
        "codec-profile-string", "codec-profile-wrong-type",
        "codec-profile-conditions-string", "codec-profile-condition-string",
        "direct-play-profiles-over-limit", "codec-profiles-over-limit",
    }

    def validate_playback_matrix(cases: list[dict], category: str, shapes: set[str]) -> None:
        observed = {}
        for case in cases:
            alias, credential, shape = playback_shape_key(case, category)
            key = (alias, credential, shape)
            if shape not in shapes or key in observed:
                raise RuntimeError(f"Duplicate or unexpected PlaybackInfo {category} case: {case['id']}")
            observed[key] = case
        expected = {
            (alias, credential, shape)
            for alias, credential in expected_playback_contexts
            for shape in shapes
        }
        if len(cases) != len(expected) or set(observed) != expected:
            raise RuntimeError(
                f"PlaybackInfo {category} matrix is incomplete: "
                f"missing={sorted(expected - set(observed))}, unexpected={sorted(set(observed) - expected)}"
            )

    validate_playback_matrix(malformed_playback_body_shapes, "body", expected_playback_body_shapes)
    validate_playback_matrix(playback_boolean_shape_cases, "boolean", expected_playback_boolean_shapes)
    validate_playback_matrix(playback_profile_shape_cases, "profile", expected_playback_profile_shapes)
    if any(case["response"]["status"] != 422 for case in malformed_playback_body_shapes):
        raise RuntimeError("Malformed PlaybackInfo top-level body shapes must fail validation")
    for case in playback_boolean_shape_cases:
        _, _, shape = playback_shape_key(case, "boolean")
        response = case["response"]
        if shape.endswith("coerces-false"):
            payload = response.get("json", {})
            if response["status"] != 200 or payload.get("ErrorCode") != "NoCompatibleStream" or payload.get("MediaSources") != []:
                raise RuntimeError(f"PlaybackInfo false-coercion case changed semantics: {case['id']}")
        elif response["status"] != 422:
            raise RuntimeError(f"Malformed PlaybackInfo boolean was not rejected: {case['id']}")
    for case in playback_profile_shape_cases:
        payload = case["response"].get("json", {})
        if (
            case["response"]["status"] != 200
            or payload.get("ErrorCode") != "NoCompatibleStream"
            or payload.get("MediaSources") != []
        ):
            raise RuntimeError(f"Malformed nested PlaybackInfo profile changed fail-closed behavior: {case['id']}")
    bitrate_size_cases = [
        case for case in catalog_doc["cases"] if "-bitrate-size-" in case["id"]
    ]
    expected_bitrate_values = {
        "minimum": ("1", 200), "maximum": ("5000000", 200),
        "zero": ("0", 400), "negative": ("-1", 400),
        "non-integer": ("invalid", 400), "above-limit": ("5000001", 400),
    }
    bitrate_matrix = {}
    for case in bitrate_size_cases:
        match = re.fullmatch(
            r"compat\.(canonical|emby)-bitrate-size-(minimum|maximum|zero|negative|non-integer|above-limit)-(x-emby-token|authorization)",
            case["id"],
        )
        if match is None:
            raise RuntimeError(f"Bitrate boundary fixture has an unexpected ID: {case['id']}")
        alias, value_class, credential = match.groups()
        key = (alias, value_class, credential)
        if key in bitrate_matrix:
            raise RuntimeError(f"Duplicate bitrate boundary fixture: {case['id']}")
        expected_size, expected_status = expected_bitrate_values[value_class]
        response = case["response"]
        if case.get("request", {}).get("query", {}).get("Size") != expected_size or response["status"] != expected_status:
            raise RuntimeError(f"Bitrate boundary size/status changed: {case['id']}")
        if expected_status == 200:
            binary = response.get("binary", {})
            if binary.get("size_bytes") != int(expected_size) or binary.get("content_type") != "application/octet-stream":
                raise RuntimeError(f"Bitrate response length or media type changed: {case['id']}")
        bitrate_matrix[key] = case
    expected_bitrate_keys = {
        (alias, value_class, credential)
        for alias in ("canonical", "emby")
        for value_class in expected_bitrate_values
        for credential in ("x-emby-token", "authorization")
    }
    if len(bitrate_size_cases) != 24 or set(bitrate_matrix) != expected_bitrate_keys:
        raise RuntimeError("Playback/BitrateTest must cover 2 aliases × 6 size classes × 2 credentials")

    session_capability_size_cases = [
        case for case in catalog_doc["cases"]
        if "session-capabilities-maximum-" in case["id"]
        or "session-capabilities-oversized-" in case["id"]
    ]
    capability_limits = {"maximum": (65_536, 204), "oversized": (65_537, 413)}
    capability_matrix = {}
    for case in session_capability_size_cases:
        match = re.fullmatch(
            r"compat\.(emby-)?session-capabilities-(maximum|oversized)-(x-emby-token|authorization)",
            case["id"],
        )
        if match is None:
            raise RuntimeError(f"Session-capability boundary fixture has an unexpected ID: {case['id']}")
        alias_prefix, size_class, credential = match.groups()
        alias = "emby" if alias_prefix else "canonical"
        key = (alias, size_class, credential)
        if key in capability_matrix:
            raise RuntimeError(f"Duplicate session-capability boundary fixture: {case['id']}")
        expected_bytes, expected_status = capability_limits[size_class]
        request = case.get("request", {})
        if (
            request.get("body_bytes") != expected_bytes
            or not re.fullmatch(r"[0-9a-f]{64}", request.get("body_sha256", ""))
            or "json" in request
            or case["response"]["status"] != expected_status
        ):
            raise RuntimeError(f"Session-capability boundary or body redaction changed: {case['id']}")
        capability_matrix[key] = case
    expected_capability_keys = {
        (alias, size_class, credential)
        for alias in ("canonical", "emby")
        for size_class in capability_limits
        for credential in ("x-emby-token", "authorization")
    }
    if len(session_capability_size_cases) != 8 or set(capability_matrix) != expected_capability_keys:
        raise RuntimeError("Session capabilities must cover 2 aliases × 2 sizes × 2 credentials")

    session_event_body_shapes = [
        case for case in catalog_doc["cases"]
        if ".session-event-" in case["id"]
    ]
    expected_session_event_shapes = {
        "missing-identifiers", "item-id-wrong-type", "session-id-wrong-type",
        "negative-position", "fractional-position", "paused-wrong-type",
        "unknown-item-id", "unknown-session-id",
    }
    expected_session_event_events = {"playing", "progress", "stopped"}
    session_event_contexts = {}
    session_event_routes = set()
    for case in session_event_body_shapes:
        case_id = case["id"].removeprefix("compat.")
        alias = "emby" if case_id.startswith("emby.") else "canonical"
        if alias == "emby":
            case_id = case_id.removeprefix("emby.")
        credential = "authorization" if case_id.startswith("authorization.") else "x-emby"
        if credential == "authorization":
            case_id = case_id.removeprefix("authorization.")
        match = re.fullmatch(r"session-event-(playing|progress|stopped)-(.+)", case_id)
        if match is None or match.group(2) not in expected_session_event_shapes:
            raise RuntimeError(f"Session-event fixture has an unexpected ID: {case['id']}")
        event, shape = match.groups()
        session_event_contexts[(event, alias, credential, shape)] = case
        session_event_routes.add(auth_route_key(case))
    expected_session_event_keys = {
        (event, alias, credential, shape)
        for event in expected_session_event_events
        for alias in ("canonical", "emby")
        for credential in ("x-emby", "authorization")
        for shape in expected_session_event_shapes
    }
    expected_session_routes = {
        "POST /Sessions/Playing",
        "POST /Sessions/Playing/Progress",
        "POST /Sessions/Playing/Stopped",
        "POST /emby/Sessions/Playing",
        "POST /emby/Sessions/Playing/Progress",
        "POST /emby/Sessions/Playing/Stopped",
    }
    expected_session_status = {
        (event, shape): (404 if shape.startswith("unknown-") else 422)
        for event in expected_session_event_events
        for shape in expected_session_event_shapes
    }
    if (
        len(session_event_body_shapes) != 96
        or set(session_event_contexts) != expected_session_event_keys
        or session_event_routes != expected_session_routes
        or any(
            case["response"]["status"] != expected_session_status[(event, shape)]
            for (event, _alias, _credential, shape), case in session_event_contexts.items()
        )
    ):
        raise RuntimeError(
            "Session-event body matrix must cover 3 events × 2 aliases × 2 credentials × 8 shapes"
        )
    dynamic_variant_ids = set()
    dynamic_variant_contexts = {}
    for case in dynamic_fallbacks:
        case_id = case["id"]
        if case_id.startswith("compat.wireguard-fallthrough-dynamic-"):
            variant_id = case_id.removeprefix("compat.wireguard-fallthrough-dynamic-")
            context = "wireguard"
        else:
            case_id = case_id.removeprefix("compat.dynamic-")
            for suffix, context in (
                ("-controller-jwt", "controller-jwt"),
                ("-valid-mb-x-emby", "valid-mb-x-emby"),
                ("-valid-mb-authorization", "valid-mb-authorization"),
            ):
                if case_id.endswith(suffix):
                    variant_id = case_id.removesuffix(suffix)
                    break
            else:
                raise RuntimeError(f"Dynamic-path fallback case has no auth context suffix: {case['id']}")
        dynamic_variant_ids.add(variant_id)
        dynamic_variant_contexts.setdefault(variant_id, set()).add(context)
    expected_dynamic_contexts = {
        "controller-jwt", "wireguard", "valid-mb-x-emby", "valid-mb-authorization",
    }
    missing_dynamic_contexts = {
        variant: sorted(expected_dynamic_contexts - contexts)
        for variant, contexts in dynamic_variant_contexts.items()
        if contexts != expected_dynamic_contexts
    }
    protected_dynamic_route_set = {
        f"{row['method']} {row['path']}"
        for row in auth_dispatch_entries
        if row["dispatch"] == "mediabrowser-token" and "{" in row["path"]
    }
    observed_dynamic_route_set = {
        case["route"].replace("{asset_path:path}", "{asset_path}")
        for case in dynamic_fallbacks
    }
    if protected_dynamic_route_set != observed_dynamic_route_set or missing_dynamic_contexts:
        raise RuntimeError(
            "Dynamic-path auth fallback matrix does not cover every protected route and context: "
            f"missing_routes={sorted(protected_dynamic_route_set - observed_dynamic_route_set)}, "
            f"unexpected_routes={sorted(observed_dynamic_route_set - protected_dynamic_route_set)}, "
            f"missing_contexts={missing_dynamic_contexts}"
        )
    if any(case["response"]["status"] not in {401, 403, 404} for case in dynamic_fallbacks):
        raise RuntimeError("Dynamic-path auth fallback returned a non-denial/non-miss response")
    if any(
        set(case["response"].get("json", {})) - {"detail", "error", "auth_enabled"}
        for case in dynamic_fallbacks
    ):
        raise RuntimeError("Dynamic-path auth fallback exposed non-error JSON data")
    dynamic_fallback_status_counts = {}
    for case in dynamic_fallbacks:
        key = f"{case['principal']}:{case['response']['status']}"
        dynamic_fallback_status_counts[key] = dynamic_fallback_status_counts.get(key, 0) + 1
    protected_auth_route_set = {
        f"{row['method']} {row['path']}"
        for row in auth_dispatch_entries if row["dispatch"] == "mediabrowser-token"
    }
    public_auth_route_set = {
        f"{row['method']} {row['path']}"
        for row in auth_dispatch_entries if row["dispatch"] == "public"
    }
    public_auth_dimensions = {
        "controller_jwt": "compat.public-controller-jwt-",
        "invalid_media_browser_token": "compat.public-invalid-mb-",
        "trusted_wireguard": "compat.public-wireguard-",
    }
    public_route_auth_matrix = {}
    for dimension, case_prefix in public_auth_dimensions.items():
        matched = [case for case in catalog_doc["cases"] if case["id"].startswith(case_prefix)]
        routes = {auth_route_key(case) for case in matched}
        if (
            len(matched) != len(public_auth_route_set)
            or routes != public_auth_route_set
            or any(case["response"]["status"] != 200 for case in matched)
        ):
            raise RuntimeError(
                f"Public Jellyfin auth matrix {dimension} must cover every public route with HTTP 200: "
                f"missing={sorted(public_auth_route_set - routes)}, "
                f"unexpected={sorted(routes - public_auth_route_set)}"
            )
        public_route_auth_matrix[dimension] = {
            "route_count": len(routes), "probe_count": len(matched),
            "status_counts": {"200": len(matched)},
        }
    protected_get_auth_route_set = {
        f"{row['method']} {row['path']}"
        for row in auth_dispatch_entries
        if row["method"] == "GET" and row["dispatch"] == "mediabrowser-token"
    }

    route_auth_specs = {
        "valid_x_emby_token": lambda case: (
            case["principal"] == "media-browser-viewer"
            and case.get("request", {}).get("headers", {}).get("X-Emby-Token")
            == "<media-browser-token>"
        ),
        "valid_media_browser_authorization": lambda case: (
            case["principal"] == "media-browser-viewer"
            and "<media-browser-token>" in case.get("request", {}).get("headers", {}).get("Authorization", "")
            and case.get("request", {}).get("headers", {}).get("Authorization", "").startswith("MediaBrowser ")
        ),
        "controller_jwt_denied": lambda case: case["id"].startswith("compat.protected-jwt-denied-"),
        "controller_jwt_with_invalid_x_emby_denied": lambda case: case["id"].startswith(
            "compat.protected-jwt-invalid-x-emby-denied-"
        ),
        "trusted_wireguard_denied": lambda case: case["id"].startswith("compat.protected-wireguard-denied-"),
        "wireguard_with_invalid_x_emby_denied": lambda case: case["id"].startswith(
            "compat.protected-wireguard-invalid-x-emby-denied-"
        ),
        "wireguard_with_invalid_authorization_denied": lambda case: case["id"].startswith(
            "compat.protected-wireguard-invalid-authorization-denied-"
        ),
        "invalid_x_emby_token_denied": lambda case: case["id"].startswith(
            "compat.protected-invalid-token-x-emby-denied-"
        ),
        "invalid_media_browser_authorization_denied": lambda case: case["id"].startswith(
            "compat.protected-invalid-token-authorization-denied-"
        ),
    }
    protected_route_auth_matrix = {}
    for dimension, matches_case in route_auth_specs.items():
        matched = [case for case in catalog_doc["cases"] if matches_case(case)]
        routes = {auth_route_key(case) for case in matched}
        missing_routes = sorted(protected_auth_route_set - routes)
        unexpected_routes = sorted(routes - protected_auth_route_set)
        if missing_routes or unexpected_routes:
            raise RuntimeError(
                f"Protected Jellyfin auth matrix {dimension} does not cover the route inventory: "
                f"missing={missing_routes}, unexpected={unexpected_routes}"
            )
        status_counts = {
            str(status): sum(case["response"]["status"] == status for case in matched)
            for status in sorted({case["response"]["status"] for case in matched})
        }
        if dimension.endswith("_denied") and status_counts != {"401": len(protected_auth_route_set)}:
            raise RuntimeError(
                f"Protected Jellyfin auth matrix {dimension} has unexpected outcomes: {status_counts}"
            )
        protected_route_auth_matrix[dimension] = {
            "route_count": len(routes), "probe_count": len(matched),
            "status_counts": status_counts,
        }
    auth_context_precedence_cases = [
        case for case in catalog_doc["cases"]
        if case["id"].startswith((
            "compat.auth-context-controller-jwt-keeps-mb-principal-",
            "compat.auth-context-wireguard-keeps-mb-principal-",
        ))
    ]
    if len(auth_context_precedence_cases) != 4 or any(
        case["response"]["status"] != 200 for case in auth_context_precedence_cases
    ):
        raise RuntimeError(
            "Expected four successful Users/Me MediaBrowser-principal precedence cases"
        )
    protected_get_precedence_cases = [
        case for case in catalog_doc["cases"]
        if case["id"].startswith((
            "compat.valid-mb-x-emby-with-controller-jwt-",
            "compat.valid-mb-x-emby-with-wireguard-",
        ))
    ]
    precedence_routes_by_context = {
        context: {
            auth_route_key(case)
            for case in protected_get_precedence_cases
            if f"with-{context}-" in case["id"]
        }
        for context in ("controller-jwt", "wireguard")
    }
    if (
        len(protected_get_precedence_cases) != 2 * len(protected_get_auth_route_set)
        or any(routes != protected_get_auth_route_set for routes in precedence_routes_by_context.values())
    ):
        raise RuntimeError(
            "Expected valid MediaBrowser precedence probes for every protected GET "
            "route with controller JWT and trusted WireGuard contexts"
        )
    protected_get_token_order_cases = [
        case for case in catalog_doc["cases"]
        if case["id"].startswith("compat.valid-mb-x-emby-before-other-authorization-")
    ]
    token_order_routes = {auth_route_key(case) for case in protected_get_token_order_cases}
    if (
        len(protected_get_token_order_cases) != len(protected_get_auth_route_set)
        or token_order_routes != protected_get_auth_route_set
    ):
        raise RuntimeError(
            "Expected valid competing MediaBrowser credential precedence on every protected GET route"
        )
    protected_write_auth_route_set = {
        f"{row['method']} {row['path']}"
        for row in auth_dispatch_entries
        if row["method"] not in {"GET", "HEAD", "OPTIONS"}
        and row["dispatch"] == "mediabrowser-token"
    }
    protected_write_precedence_cases = [
        case for case in catalog_doc["cases"]
        if case["id"].startswith((
            "compat.valid-mb-write-with-controller-jwt-",
            "compat.valid-mb-write-with-wireguard-",
        ))
    ]
    write_precedence_routes_by_context = {
        context: {
            auth_route_key(case)
            for case in protected_write_precedence_cases
            if f"with-{context}-" in case["id"]
        }
        for context in ("controller-jwt", "wireguard")
    }
    if (
        len(protected_write_auth_route_set) != 12
        or len(protected_write_precedence_cases) != 2 * len(protected_write_auth_route_set)
        or any(routes != protected_write_auth_route_set for routes in write_precedence_routes_by_context.values())
        or any(case["response"]["status"] == 401 for case in protected_write_precedence_cases)
    ):
        raise RuntimeError(
            "Expected valid MediaBrowser credential to reach every protected write route "
            "alongside controller JWT and trusted WireGuard contexts"
        )
    coverage = {
        "schema": "org.ozma.controller-migration.media-m0-coverage/1",
        "controller_inventory_sha256": inventory_hash,
        "a3_media_operations": {
            "total": len(a3_coverage),
            "captured": sum(row["status"] == "captured" for row in a3_coverage),
            "entries": a3_coverage,
        },
        "jellyfin_compat_handlers": {
            "total": len(compat_coverage),
            "captured": sum(row["status"] == "captured" for row in compat_coverage),
            "entries": compat_coverage,
        },
        "jellyfin_auth_dispatch_review": {
            "basis": "Static is_public_path/is_protected_path classification with valid representative route parameters; not response behavior or parity evidence.",
            "total": len(auth_dispatch_entries),
            "counts": auth_dispatch_counts,
            "entries": auth_dispatch_entries,
        },
        "jellyfin_protected_route_auth_matrix": {
            "basis": "Every protected route is exercised with valid X-Emby-Token and valid MediaBrowser Authorization credentials, controller JWT, trusted WireGuard source, and each invalid MediaBrowser credential form. Cross-context probes verify an invalid MediaBrowser token cannot fall through to a valid controller JWT or trusted WireGuard source.",
            "protected_route_count": len(protected_auth_route_set),
            "dimensions": protected_route_auth_matrix,
        },
        "jellyfin_public_route_auth_matrix": {
            "basis": "Every public compatibility operation is replayed with a controller JWT, an invalid MediaBrowser token, and a trusted WireGuard source; all retain the public route behavior.",
            "public_route_count": len(public_auth_route_set),
            "dimensions": public_route_auth_matrix,
        },
        "jellyfin_auth_context_precedence": {
            "basis": "On canonical and /emby Users/Me, a valid MediaBrowser token retains its viewer identity when a valid controller JWT or trusted WireGuard source is also present.",
            "total": len(auth_context_precedence_cases),
            "status_counts": {"200": len(auth_context_precedence_cases)},
            "cases": [
                {"id": case["id"], "route": case["route"],
                 "principal": case["principal"], "status": case["response"]["status"]}
                for case in auth_context_precedence_cases
            ],
        },
        "jellyfin_protected_get_context_precedence": {
            "basis": "Every protected GET route is replayed with a valid X-Emby-Token alongside a valid controller JWT and trusted WireGuard source; each response must match the valid-token-only baseline byte-for-byte.",
            "protected_get_route_count": len(protected_get_auth_route_set),
            "total": len(protected_get_precedence_cases),
            "context_counts": {
                "controller_jwt": sum("with-controller-jwt-" in case["id"] for case in protected_get_precedence_cases),
                "trusted_wireguard": sum("with-wireguard-" in case["id"] for case in protected_get_precedence_cases),
            },
            "status_counts": {
                str(status): sum(case["response"]["status"] == status for case in protected_get_precedence_cases)
                for status in sorted({case["response"]["status"] for case in protected_get_precedence_cases})
            },
        },
        "jellyfin_protected_write_context_precedence": {
            "basis": "Every protected non-GET compatibility route is replayed with valid X-Emby-Token, MediaBrowser Authorization, X-Emby-Token plus controller JWT, and X-Emby-Token from trusted WireGuard; every response must match the valid X-Emby-Token-only baseline byte-for-byte.",
            "protected_write_route_count": len(protected_write_auth_route_set),
            "total": len(protected_write_precedence_cases),
            "response_parity": "all route responses match valid X-Emby-Token-only baseline byte-for-byte",
            "context_counts": {
                "controller_jwt": sum("with-controller-jwt-" in case["id"] for case in protected_write_precedence_cases),
                "trusted_wireguard": sum("with-wireguard-" in case["id"] for case in protected_write_precedence_cases),
            },
            "status_counts": {
                str(status): sum(case["response"]["status"] == status for case in protected_write_precedence_cases)
                for status in sorted({case["response"]["status"] for case in protected_write_precedence_cases})
            },
        },
        "jellyfin_protected_get_token_source_precedence": {
            "basis": "Every protected GET route is replayed with Alice's valid X-Emby-Token before another viewer's valid MediaBrowser Authorization; each response must match Alice's token-only baseline byte-for-byte.",
            "protected_get_route_count": len(protected_get_auth_route_set),
            "total": len(protected_get_token_order_cases),
            "status_counts": {
                str(status): sum(case["response"]["status"] == status for case in protected_get_token_order_cases)
                for status in sorted({case["response"]["status"] for case in protected_get_token_order_cases})
            },
        },
        "jellyfin_protected_invalid_token_fallbacks": {
            "basis": "Response-level probes send invalid X-Emby-Token and MediaBrowser Authorization credentials to every protected handler with a valid representative path; all must return 401.",
            "total": len(protected_invalid_token_fallbacks),
            "credential_status_counts": {
                f"{credential}:{status}": sum(
                    case["response"]["status"] == status
                    and f"protected-invalid-token-{credential}-denied-" in case["id"]
                    for case in protected_invalid_token_fallbacks
                )
                for credential in ("x-emby", "authorization")
                for status in sorted({
                    case["response"]["status"] for case in protected_invalid_token_fallbacks
                    if f"protected-invalid-token-{credential}-denied-" in case["id"]
                })
            },
            "entries": [
                {"id": case["id"], "credential": (
                     "authorization" if "-authorization-denied-" in case["id"] else "x-emby"),
                 "route": case["route"],
                 "status": case["response"]["status"]}
                for case in protected_invalid_token_fallbacks
            ],
        },
        "jellyfin_dynamic_path_fallbacks": {
            "basis": "Every protected dynamic route template is exercised for each supported invalid path-value class under controller JWT, trusted WireGuard, valid X-Emby-Token, and valid MediaBrowser Authorization. No probe uses provider credentials or a live provider.",
            "route_templates": len(protected_dynamic_route_set),
            "path_variants": len(dynamic_variant_ids),
            "contexts_per_variant": len(expected_dynamic_contexts),
            "probes": len(dynamic_fallbacks),
            "by_principal_status": dict(sorted(dynamic_fallback_status_counts.items())),
            "cases": [
                {"id": case["id"], "route": case["route"],
                 "principal": case["principal"], "status": case["response"]["status"]}
                for case in dynamic_fallbacks
            ],
        },
        "jellyfin_user_query_fallbacks": {
            "basis": "Response-level probes vary malformed or unknown user IDs across every captured user-query compatibility route and both valid MediaBrowser header forms.",
            "total": len(malformed_user_query_fallbacks),
            "route_count": len(user_query_routes_by_index),
            "value_classes": len(expected_user_id_value_classes),
            "credential_forms": 2,
            "by_principal_status": {
                f"{principal}:{status}": sum(
                    case["principal"] == principal and case["response"]["status"] == status
                    for case in malformed_user_query_fallbacks
                )
                for principal in sorted({case["principal"] for case in malformed_user_query_fallbacks})
                for status in sorted({case["response"]["status"] for case in malformed_user_query_fallbacks})
                if any(
                    case["principal"] == principal and case["response"]["status"] == status
                    for case in malformed_user_query_fallbacks
                )
            },
            "cases": [
                {"id": case["id"], "route": case["route"],
                 "status": case["response"]["status"]}
                for case in malformed_user_query_fallbacks
            ],
        },
        "jellyfin_user_body_fallbacks": {
            "basis": "PlaybackInfo rejects malformed or unknown body UserId values for canonical and /emby paths under both supported MediaBrowser credential forms.",
            "total": len(malformed_user_body_fallbacks),
            "route_count": len(user_body_routes),
            "value_classes": len(expected_user_id_value_classes),
            "credential_forms": 2,
            "by_principal_status": {
                f"{principal}:{status}": sum(
                    case["principal"] == principal and case["response"]["status"] == status
                    for case in malformed_user_body_fallbacks
                )
                for principal in sorted({case["principal"] for case in malformed_user_body_fallbacks})
                for status in sorted({case["response"]["status"] for case in malformed_user_body_fallbacks})
                if any(
                    case["principal"] == principal and case["response"]["status"] == status
                    for case in malformed_user_body_fallbacks
                )
            },
            "cases": [
                {"id": case["id"], "route": case["route"],
                 "status": case["response"]["status"]}
                for case in malformed_user_body_fallbacks
            ],
        },
        "jellyfin_playback_info_body_shapes": {
            "basis": "PlaybackInfo requires DeviceProfile to be an object and EnableDirectPlay/EnableTranscoding to be booleans; missing or wrong-typed values must fail before session creation across canonical and /emby aliases and both MediaBrowser credential forms.",
            "total": len(malformed_playback_body_shapes),
            "by_status": {
                str(status): sum(case["response"]["status"] == status for case in malformed_playback_body_shapes)
                for status in sorted({case["response"]["status"] for case in malformed_playback_body_shapes})
            },
            "cases": [
                {"id": case["id"], "route": case["route"],
                 "status": case["response"]["status"]}
                for case in malformed_playback_body_shapes
            ],
        },
        "jellyfin_playback_info_boolean_values": {
            "basis": "The Python reference's non-strict Pydantic bool fields coerce numeric zero and the string 'false' to false; null and container values are rejected. Every accepted false-coercion case uses an empty profile and disabled other option to assert NoCompatibleStream without creating a playback session.",
            "total": len(playback_boolean_shape_cases),
            "by_status": {
                str(status): sum(
                    case["response"]["status"] == status
                    for case in playback_boolean_shape_cases
                )
                for status in sorted({case["response"]["status"] for case in playback_boolean_shape_cases})
            },
            "cases": [
                {"id": case["id"], "route": case["route"],
                 "status": case["response"]["status"]}
                for case in playback_boolean_shape_cases
            ],
        },
        "jellyfin_playback_info_nested_profile_shapes": {
            "basis": "Malformed nested DirectPlayProfiles and CodecProfiles fail closed with NoCompatibleStream, no media source, and no session creation across canonical and /emby routes and both MediaBrowser credential forms.",
            "total": len(playback_profile_shape_cases),
            "by_status": {
                str(status): sum(
                    case["response"]["status"] == status
                    for case in playback_profile_shape_cases
                )
                for status in sorted({case["response"]["status"] for case in playback_profile_shape_cases})
            },
            "cases": [
                {"id": case["id"], "route": case["route"],
                 "status": case["response"]["status"]}
                for case in playback_profile_shape_cases
            ],
        },
        "jellyfin_session_event_body_shapes": {
            "basis": "Strict session-event body shape and identifier probes exercise Playing, Progress, and Stopped on canonical and /emby aliases with both MediaBrowser credential forms.",
            "total": len(session_event_body_shapes),
            "event_count": len(expected_session_event_events),
            "route_count": len(session_event_routes),
            "value_classes": len(expected_session_event_shapes),
            "credential_forms": 2,
            "by_status": {
                str(status): sum(case["response"]["status"] == status for case in session_event_body_shapes)
                for status in sorted({case["response"]["status"] for case in session_event_body_shapes})
            },
            "cases": [
                {"id": case["id"], "route": case["route"],
                 "status": case["response"]["status"]}
                for case in session_event_body_shapes
            ],
        },
        "jellyfin_bitrate_size_boundaries": {
            "basis": "Playback/BitrateTest checks minimum/maximum byte counts and rejected query values under both MediaBrowser credential forms and route aliases.",
            "alias_count": 2,
            "credential_forms": 2,
            "value_classes": len(expected_bitrate_values),
            "total": len(bitrate_size_cases),
            "status_counts": {
                str(status): sum(case["response"]["status"] == status for case in bitrate_size_cases)
                for status in sorted({case["response"]["status"] for case in bitrate_size_cases})
            },
        },
        "jellyfin_session_capability_body_limits": {
            "basis": "Sessions/Capabilities/Full verifies the exact 64 KiB accepted boundary and first rejected byte across aliases and MediaBrowser credentials, retaining only body length and digest.",
            "alias_count": 2,
            "credential_forms": 2,
            "size_classes": len(capability_limits),
            "total": len(session_capability_size_cases),
            "status_counts": {
                str(status): sum(case["response"]["status"] == status for case in session_capability_size_cases)
                for status in sorted({case["response"]["status"] for case in session_capability_size_cases})
            },
        },
        "domain_scenarios": {
            "captured": [
                "scoped catalog reads, cross-principal denials, and local metadata/identity writes",
                "provider failure without false no-match",
                "Radarr download_status matching across bounded pages, complete absence, later-page match, queue-change and pagination-bound outcomes, import failure, HTTP 401, malformed response, and timeout outcomes, with typed RPC request/response projection",
                "Seerr exact title/year find and viewer-scoped status/request-ID selection, sanitized HTTP 503 find/status failures that do not report no-match or absence, already-exists and successful typed request outcomes, lost-reply now_exists/unknown and definite rejection projections, newest-cursor bootstrap, and filtered feed projection across excluded 4K, inactive, and other-user entries",
                "Jellyfin search, PlaybackInfo, and episode-list provider reads through the active voice RPC source methods, including sanitized search and PlaybackInfo provider failures that do not report false no-match results, plus a sanitized episode-list failure through the public voice-sequence handler",
                "Home Assistant TV power state read, conditional turn_on/readback, already-on no-write, HTTP 503 state-read failure without a wake write, HTTP 503 turn_on outcome with one attempt and no false on-state, and lost turn_on replies reconciled by bounded readback as confirmed-on or still-off without retry/provider detail, through media_router using a fake transport with the bearer token omitted",
                "Kodi JSON-RPC active-player read, exact-item movie playback through the actual media-router workflow, lost Player.Open reply reconciled by exact-item readback without retry, pause/resume/seek/stop control readback, idempotent pause, no-active, ambiguous-player and wrong-grant no-write outcomes, single-attempt Player.Open/PlayPause/Seek/Stop command uncertainty, confirmed applied-then-lost PlayPause/Seek/Stop outcomes, sanitized post-command readback failures without retry for pause/seek/stop, sanitized HTTP 401/503 and transport failures, invalid JSON and JSON-RPC shape, and a sanitized -32601 error code through the production HTTP adapter with Basic credentials and provider text omitted",
                "Jellyfin paged full sync, overlap delta, metadata revision without DateLastSaved, partial failure, changed page totals, and rejected credential outcomes",
                "FFmpeg local presentation probing, AV1 codec identification, bounded subprocess outcomes, and build fingerprint stability",
                "durable catalog and sync cursor state across index reopen",
                "Jellyfin compatibility token, server identity, revocation, and private SQLite permissions across runtime reopen (not owner hand-off)",
                "Jellyfin direct-stream fallback from an invalid playback ticket to a valid MediaBrowser header on canonical and /emby routes",
                "Jellyfin PlaybackInfo probe failure returns HTTP 404 without creating a playback session, across canonical and /emby routes and both MediaBrowser credential forms",
                "Jellyfin PlaybackInfo rejects missing or non-object DeviceProfile bodies with HTTP 422 and no session mutation across canonical and /emby routes and both MediaBrowser credential forms",
                "authorized Jellyfin PlaybackInfo and direct-stream routes fail closed when their provider source mapping disappears, on canonical and /emby aliases and both credential forms",
                "protected Jellyfin endpoint rejects a valid controller JWT and trusted WireGuard source without a MediaBrowser token",
                "canonical and /emby non-UUID item/user, unsupported DisplayPreferences, and unlisted artwork fallthroughs return no useful content for JWT/WireGuard principals",
                "malformed, invalid-version, invalid-variant, non-hex, and unknown user IDs are denied across all 22 protected user-query route aliases for both MediaBrowser header forms",
                "malformed, invalid-version, invalid-variant, non-hex, and unknown PlaybackInfo body UserId values return 404 on canonical and /emby routes for both MediaBrowser credential forms",
                "strict PlaybackInfo session-event bodies reject wrong types, missing identifiers, invalid positions, and unknown item/session IDs across Playing, Progress, and Stopped canonical and /emby routes",
                "route-derived malformed UUID, session, artwork index/type, preference, and asset path values are denied for every protected route template with a corresponding dynamic path parameter, across controller JWT, trusted WireGuard, and both MediaBrowser header forms",
                "36 additional malformed, out-of-range, encoded-separator, or double-encoded-separator path variants across item suffixes, user paths, artwork indexes, PlaybackInfo, direct streams, and HLS routes are denied without media data for controller JWT, trusted WireGuard, and both MediaBrowser header forms",
                "idempotent acquisition recovery and state progression across restarts with typed begin/list/transition request and response vectors",
                "successful synthetic HLS package manifest and segment publication",
                "ready HLS session reopen, abandoned-build cleanup, and expired-session/package cleanup",
                "authorized HLS API session creation, playlist/segment delivery, cross-principal denial, close, and post-close denial",
                "compatibility HLS ticket-only master, variant, and segment reads on canonical and /emby routes, with invalid-ticket denial and post-stop denial",
                "canonical and /emby compatibility HLS paths reject encoded traversal and unlisted assets; a valid ticket cannot read an authorized-name segment or a package root replaced by a symlink to outside sentinels, and restored assets return identical bytes",
                "Jellyfin PlaybackInfo returns HTTP 503 and removes its HLS reservation when packaging fails, across canonical and /emby routes and both MediaBrowser credential forms",
                "Jellyfin PlaybackInfo session-limit response revokes its unpublished stream ticket and removes the HLS reservation/package, across canonical and /emby routes and both MediaBrowser credential forms",
                "Jellyfin PlaybackInfo session-store failure returns HTTP 503 and removes its unpublished ticket and HLS reservation/package, across canonical and /emby routes and both MediaBrowser credential forms",
                "Jellyfin PlaybackInfo ticket-limit and ticket-store failures return HTTP 429/503 and remove their HLS reservation/package, across canonical and /emby routes and both MediaBrowser credential forms",
                "ambiguous playback decision", "Seerr lost-reply recovery",
                "matching exact-item receiver readback through the Kodi adapter and media-router workflow", "mismatched receiver readback",
                "receiver open reply lost without retry",
                "acknowledged receiver open without active-player readback remains unknown without retry",
                "explicit resume-option rejection retries once without options and requires exact-item readback",
            ],
            "rust_parity_pending": [
                "replay P1-derived JSON key-order, arbitrary-precision integer, and NaN-rejection vectors through the Rust media worker and edge",
                "replay the 12 direct-stream ordered credential-context vectors through the A4.9/ABI 1.6 edge and Rust media worker, including forwarding and log redaction",
            ],
            "contract_handoff_open": [
                "remaining route scope and fault vectors",
                "remaining provider adapter and fault matrix; direct fixtures cover Jellyfin reads/failure, Seerr find/status HTTP failures and request recovery, Radarr queue outcomes, Home Assistant wake/readback/state-read/turn_on HTTP failure and lost-reply reconciliation, and Kodi active-player/auth/server/transport/malformed-response/JSON-RPC errors plus playback and control workflows; other provider methods and fault cross-products remain open",
                "remaining RPC method-level request/response vectors; direct typed vectors cover Seerr find/status/request/requested_movies, sanitized find/status failures, and recovery outcomes, Jellyfin search/PlaybackInfo/episodes and a public voice-sequence episode-list failure, Radarr download_status, and media.acquisitions begin/list/transition; dormant grant/revoke methods and no media events are declared",
                "granted resource lease lifecycle",
                "remaining receiver outcomes; direct fixtures cover exact-item playback readback, pause/resume/seek/stop confirmation, already-paused idempotence, no-active and ambiguous active-player no-write behavior, mismatched granted-offer no-write behavior, lost Player.Open reply with exact-item reconciliation and no retry, acknowledged open without readback, resume-option fallback, single-attempt Kodi Player.Open/PlayPause/Seek/Stop command uncertainty, applied-then-lost PlayPause/Seek/Stop readback reconciliation, and failed post-command readback for pause/seek/stop without retry; other launch/control fault cross-products and physical-output outcomes remain open",
                "A4.9/ABI 1.6 ordered credential context and redacted forwarding conformance",
            ],
        },
    }
    inventory = {
        "schema": "org.ozma.controller-migration.media-m0-inventory/1",
        "controller_inventory_sha256": inventory_hash,
        "fixture_capture": "docs/media-migration/m0/capture.py",
        "a3_media_route_count": len(a3_routes),
        "a3_media_routes": a3_routes,
        "jellyfin_compat_handler_count": len(compat),
        "jellyfin_compat_handlers": compat,
        "coverage_status": "inventory captured; see coverage.json for route-level fixture coverage",
    }
    rust_wire_parity = {
        "schema": "org.ozma.media.rust-wire-parity/1",
        "status": "acceptance-vectors-pending-rust-implementation",
        "source": {
            "gate": "P1 grid pilot",
            "report": "/applications/data/projects/ozma-wt/ozma-p1/ozma-controller/gate/P1-RESULTS.md",
            "purpose": "Carry observed cross-language wire requirements into R-media parity review.",
        },
        "vectors": [
            {
                "id": "json-object-key-order",
                "wire_json": '{"marks":{"z":1,"a":2}}',
                "expected_wire_json": '{"marks":{"z":1,"a":2}}',
                "requirement": "Preserve the received JSON object key order through decode, handling, and encode.",
                "p1_observation": "Rust serialized the nested keys as a then z; Python preserved z then a.",
                "serde_json_features": ["preserve_order"],
            },
            {
                "id": "integer-beyond-u64",
                "wire_json": '{"priority":1180591620717411303424}',
                "expected_wire_json": '{"priority":1180591620717411303424}',
                "requirement": "Preserve an integer larger than 64 bits exactly; do not coerce it to floating point or exponent notation.",
                "p1_observation": "Rust emitted 1.1805916207174113e+21 while Python retained the exact integer.",
                "serde_json_features": ["arbitrary_precision"],
            },
            {
                "id": "nan-rejected-on-wire",
                "wire_json": '{"priority":NaN}',
                "expected": "reject-before-handler-with-protocol-error",
                "requirement": "Reject NaN at the wire boundary; NaN is not a JSON number in the capability protocol.",
                "p1_observation": "Python's permissive JSON parser accepted NaN; Rust rejected it. The media contract adopts rejection by design.",
                "serde_json_features": [],
            },
        ],
        "credential_context": {
            "target": "A4.9 / SDK revision 9 / ABI 1.6",
            "status": "acceptance-vectors-pending-sdk-and-rust-implementation",
            "source_order": [
                {"in": "query", "name": "api_key"},
                {"in": "header", "name": "x-emby-token"},
                {"in": "header", "name": "authorization"},
            ],
            "context_field": "http.context.credentials",
            "vectors": credential_context_vectors,
            "wire_requirements": [
                "Include every present declared source in the declared order as {kind, in, name, value}.",
                "Preserve the sanitized test value exactly in context.credentials; production values are secret and must never be logged.",
                "Strip api_key, x-emby-token, and authorization from the forwarded request whenever those credential sources are present.",
                "Keep non-credential request data such as Range and PlaySessionId intact.",
                "Expose context.credentials only on ABI 1.6 or later; older workers do not receive the additive field.",
            ],
        },
        "implementation_notes": [
            "These are acceptance vectors, not evidence that the Rust media worker currently passes.",
            "Replay them through the capability edge and the media handler after B1, K-media, and dependency contracts unblock R-media.impl.",
            "Retain raw wire strings in evidence so key order, integer spelling, and rejection are observable.",
        ],
    }
    docs = {
        "inventory.json": inventory,
        "coverage.json": coverage,
        "catalog.json": catalog_doc,
        "decisions.json": decision_doc,
        "recovery.json": recovery_doc,
        "radarr.json": radarr_doc,
        "seerr-feed.json": seerr_feed_doc,
        "provider-rpc.json": media_provider_rpc_doc,
        "jellyfin-sync.json": jellyfin_sync_doc,
        "probe.json": probe_doc,
        "durability.json": durability_doc,
        "acquisition.json": acquisition_doc,
        "hls.json": hls_doc,
        "rust-wire-parity.json": rust_wire_parity,
    }
    return {name: json.dumps(_compact(doc), indent=2, ensure_ascii=False) + "\n" for name, doc in docs.items()}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    files = render()
    OUT.mkdir(parents=True, exist_ok=True)
    stale = []
    for name, value in files.items():
        path = OUT / name
        if not path.exists() or path.read_text() != value:
            stale.append(name)
    if args.check:
        if stale:
            print("stale: " + ", ".join(stale))
            return 1
        print("M0 fixtures up to date")
        return 0
    for name, value in files.items():
        (OUT / name).write_text(value, encoding="utf-8")
    print("captured: " + ", ".join(files))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
