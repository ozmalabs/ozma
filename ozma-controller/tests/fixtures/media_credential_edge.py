# SPDX-License-Identifier: AGPL-3.0-only
"""Private pipe peer for the ignored ControllerEdge test. Never print request data."""

import hashlib
import json
import logging
import os
from pathlib import Path
import secrets
import sqlite3
import sys
from datetime import datetime, timezone


def setup(root):
    # Keep unrelated app initialization private to this fixture process.
    os.environ['OZMA_MOBILE_STATE_DIR'] = str(root / 'mobile_state')
    os.environ['OZMA_DATA_DIR'] = str(root)
    os.environ['OZMA_NODE_COMPONENT_STORE'] = str(root / 'node_components')
    import mesh_network
    mesh_network.CONFIG_PATH = root / 'mesh_network.json'
    from api import build_app
    from auth import AuthConfig
    from delivery_offers import (
        DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness,
    )
    from jellyfin_compat import JellyfinCompatibilityRuntime
    from media_index import MediaIndex, ProviderMediaItem
    from scenarios import ScenarioManager
    from state import AppState
    from stream import StreamManager
    from transport import IdentityKeyPair
    from users import UserManager

    scope = "viewer:edge"
    source = root / "source"
    source.mkdir(mode=0o700)
    os.environ["OZMA_MEDIA_SOURCE_ROOTS"] = json.dumps([str(source)])
    path = source / "sample.mp4"
    path.write_bytes(b"0123456789abcdef")

    class LocalAdapter:
        async def resolve_local_item_path(self, *, item_id, allowed_roots):
            assert item_id == "movie" and source in allowed_roots
            return path

    index = MediaIndex(root / "catalog.sqlite")
    index.sync("jellyfin", scope, [ProviderMediaItem(
        "jellyfin", "movie", scope, "Sample", "movie", "rev", {}, provider_ids={"Tmdb": "123"},
    )], completed=True, cursor="edge")
    identity = index.get_catalog_item(scope, "jellyfin", "movie")["media_identity"]
    now = datetime.now(timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback, source_revision="rev", observed_at=now,
        reference="local-sample", provider_item_id="movie",
        content_sha256=hashlib.sha256(path.read_bytes()).hexdigest(),
        destination_path_sha256=hashlib.sha256(str(path).encode()).hexdigest(),
    )
    index.put_delivery_offer(DeliveryOffer(
        offer_id="offer", work_id=identity["work_id"], edition_id=identity["edition_id"],
        rendition_id="source", provider="jellyfin", provider_item_id="movie", principal_scope=scope,
        source_revision="rev", readiness=OfferReadiness.ready, observed_at=now,
        width=640, height=360, video_codec="h264", verified_readiness_evidence=evidence,
    ))
    index.put_offer_grant(OfferGrant(
        grant_id="grant", offer_id="offer", principal_scope=scope, permissions=frozenset({"playback.read"}),
    ))
    users = UserManager(root / "users.json")
    password = secrets.token_urlsafe(24)
    for name in ("viewer", "other"):
        users.create_user(name, name.title(), password=password)
    db = root / "compat.sqlite"
    runtime = JellyfinCompatibilityRuntime(user_manager=users, database_path=db)
    state = AppState(node_token_store_path=root / "nodes.json")
    app = build_app(
        state, ScenarioManager(root / "scenarios.json", state),
        streams=StreamManager(state, static_dir=root / "streams"), auth_config=AuthConfig(enabled=True),
        jwt_keypair=IdentityKeyPair.generate(), user_manager=users, jellyfin_compat_runtime=runtime,
    )
    valid, viewer = runtime.authenticate("viewer", password)
    other, second = runtime.authenticate("other", password)
    expired, _ = runtime.authenticate("viewer", password)
    revoked, _ = runtime.authenticate("viewer", password)
    app.state.media_catalog_runtime = (index, LocalAdapter(), scope, viewer.id)
    app.state.media_index = index
    item = runtime.compat_item_id(viewer.id, scope, "jellyfin", "movie")
    binding = (viewer.id, item, "offer", "grant")
    session = runtime.create_playback_session(valid, *binding)
    ticket, stale, cancelled = [runtime.issue_stream_ticket(valid, *binding) for _ in range(3)]
    foreign = runtime.issue_stream_ticket(other, second.id, item, "offer", "grant")
    another_item = runtime.compat_item_id(viewer.id, scope, "jellyfin", "another")
    misplaced = runtime.issue_stream_ticket(valid, viewer.id, another_item, "offer", "grant")
    orphan = runtime.issue_stream_ticket(revoked, *binding)
    assert runtime.revoke_stream_ticket(cancelled)
    assert runtime.revoke(revoked)
    # Age just these issued rows; no sleeping or process-wide clock changes.
    with sqlite3.connect(db) as connection:
        connection.execute("UPDATE compat_tokens SET expires_at=1 WHERE token_hash=?",
                           (hashlib.sha256(expired.encode()).hexdigest(),))
        connection.execute("UPDATE compat_stream_tickets SET expires_at=1 WHERE ticket_hash=?",
                           (hashlib.sha256(stale.encode()).hexdigest(),))

    bad = secrets.token_urlsafe(32)
    # label, query ticket, X-Emby-Token, MediaBrowser token, expected status
    cases = [
        ("ticket-first", ticket, other, bad, 206),
        ("ticket-alone", ticket, None, None, 206),
        ("fallback-emby", bad, valid, None, 206),
        ("fallback-authorization", bad, None, valid, 206),
        ("invalid-ticket", bad, None, None, 401),
        ("first-header-wins", bad, bad, valid, 401),
        ("valid-first-header", bad, valid, other, 206),
        ("expired-ticket", stale, None, None, 401),
        ("revoked-ticket", cancelled, None, None, 401),
        ("revoked-parent", orphan, None, None, 401),
        ("expired-fallback", stale, None, valid, 206),
        ("revoked-fallback", cancelled, valid, None, 206),
        ("expired-login", None, expired, None, 401),
        ("revoked-login", None, None, revoked, 401),
        ("wrong-user", None, other, valid, 403),
        ("wrong-ticket-user", foreign, valid, None, 403),
        ("wrong-item", misplaced, None, None, 401),
        ("full", ticket, None, None, 200),
        ("unsatisfiable", None, None, valid, 416),
    ]
    return app, item, session, cases


def get(client, path, query, headers):
    response = client.get(path + "?" + query, headers=headers)
    return dict(status=response.status_code, body=list(response.content), headers={
        name: response.headers[name] for name in ("content-range", "accept-ranges", "content-length", "etag")
        if name in response.headers
    })


def run(pipe):
    repo = Path(__file__).resolve().parents[3]
    sys.path[:0] = [str(repo), str(repo / "controller")]
    from fastapi.testclient import TestClient

    app, item, session, cases = setup(Path.cwd())
    with TestClient(app) as client:
        for alias, prefix in (("canonical", ""), ("emby", "/emby")):
            path = f"{prefix}/Videos/{item}/stream"
            for label, ticket, emby, auth, status in cases:
                query = "PlaySessionId=" + session
                headers = {} if status == 200 else {"range": "bytes=32-" if status == 416 else "bytes=5-10"}
                raw_query = query + ("&api_key=" + ticket if ticket else "")
                raw_headers = headers.copy()
                if auth:
                    raw_headers["authorization"] = f'MediaBrowser Client="Edge", Token="{auth}"'
                if emby:
                    raw_headers["x-emby-token"] = emby
                direct = get(client, path, raw_query, raw_headers)
                print(json.dumps(dict(label=alias + "/" + label, uri=path + "?" + raw_query,
                                      headers=raw_headers, status=status, direct=direct)), file=pipe, flush=True)

                request = json.loads(sys.stdin.readline())
                assert request["path"] == path and request["route"] == alias
                assert request["query"] == query and request["headers"] == [list(h) for h in headers.items()]
                credentials = request["context"]["credentials"]
                expected = [("query", "api_key", ticket), ("header", "x-emby-token", emby),
                            ("header", "authorization", raw_headers.get("authorization"))]
                assert credentials == [{"in": source, "kind": "jellyfin_stream", "name": name, "value": value}
                                       for source, name, value in expected if value]
                assert request["context"]["credential"] == credentials[0]
                # Reconstruct exclusively from the worker envelope, never the direct request.
                forwarded = dict(request["headers"])
                forwarded_query = request["query"]
                for entry in credentials:
                    if entry["in"] == "query":
                        forwarded_query += "&" + entry["name"] + "=" + entry["value"]
                    else:
                        forwarded[entry["name"]] = entry["value"]
                result = get(client, request["path"], forwarded_query, forwarded)
                print(json.dumps(result), file=pipe, flush=True)
    print("null", file=pipe, flush=True)


if __name__ == "__main__":
    logging.disable(logging.CRITICAL)
    with os.fdopen(os.dup(1), "w") as pipe:
        os.dup2(2, 1)
        run(pipe)
