from __future__ import annotations

from datetime import datetime, timedelta, timezone
import importlib.util
import json
import os
from pathlib import Path
import socket
import sqlite3
import stat
import subprocess
import sys
import threading
from types import SimpleNamespace

import httpx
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
from controller.media_playback import PlaybackOwnerRegistry
from controller.media_playback_config import validate_playback_database_path
from controller.media_playback_sqlite import (
    BOOT_ID_PATH,
    SqlitePlaybackOwnerRegistry,
)
from controller.scenarios import ScenarioManager
from controller.state import AppState
from controller.transport import IdentityKeyPair

pytestmark = pytest.mark.unit

REPO_ROOT = Path(__file__).resolve().parents[3]
SCOPE = "viewer:user-1"
USER_ID = "user-1"
OFFER_ID = "offer:shared:one"
OWNER_ID = "owner:living-room"


def _load_service_module():
    spec = importlib.util.spec_from_file_location(
        "ozma_media_service_shared_playback",
        REPO_ROOT / "scripts" / "ozma_media_service.py",
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _offer(
    *,
    at: datetime | None = None,
    scope: str = SCOPE,
    offer_id: str = OFFER_ID,
    work_id: str = "movie:tmdb:329865",
    edition_id: str = "jellyfin:jf-shared",
    rendition_id: str = "h264-720p",
    provider: str = "jellyfin",
    provider_item_id: str = "jf-shared",
    revision: str = "r1",
) -> DeliveryOffer:
    now = at or datetime.now(timezone.utc)
    evidence = OfferEvidence(
        kind=OfferEvidenceKind.destination_readback,
        source_revision=revision,
        observed_at=now,
        reference=f"{provider}:{provider_item_id}:{revision}",
        provider_item_id=provider_item_id,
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
        rendition_id=rendition_id,
        provider=provider,
        provider_item_id=provider_item_id,
        principal_scope=scope,
        source_revision=revision,
        readiness=OfferReadiness.ready,
        observed_at=now,
        width=1280,
        height=720,
        video_codec="h264",
        verified_readiness_evidence=evidence,
    )


def _grant(offer: DeliveryOffer, grant_id: str, now: datetime) -> OfferGrant:
    return OfferGrant(
        grant_id=grant_id,
        offer_id=offer.offer_id,
        principal_scope=offer.principal_scope,
        permissions=frozenset({"playback.read"}),
        valid_from=now - timedelta(seconds=1),
        valid_until=now + timedelta(hours=1),
    )


class _RealCatalog:
    def __init__(self, path: Path, *, scope: str = SCOPE) -> None:
        self.path = path
        self.scope = scope
        self.index = MediaIndex(path)
        now = datetime.now(timezone.utc)
        self.index.sync(
            "jellyfin",
            scope,
            [ProviderMediaItem(
                provider="jellyfin",
                provider_item_id="jf-shared",
                principal_scope=scope,
                title="Arrival",
                media_type="movie",
                source_revision="r1",
                provider_ids={"tmdb": "329865"},
                raw_reference={"Id": "jf-shared"},
                observed_at="2026-12-20T00:00:00Z",
            )],
            cursor="c1",
            completed=True,
            full_scan=True,
        )
        self.offer = _offer(at=now, scope=scope)
        self.grant = _grant(self.offer, "grant:shared:one", now)
        assert self.index.put_delivery_offer(self.offer) is True
        self.index.put_offer_grant(self.grant)


class _SharedApp:
    def __init__(
        self,
        tmp_path: Path,
        *,
        name: str,
        catalog: _RealCatalog,
        keypair: IdentityKeyPair,
        catalog_path: Path,
    ) -> None:
        # Each app owns its own catalog connection and playback registry while
        # both point at the same real SQLite files.
        self.index = MediaIndex(catalog_path)
        self.state = AppState()
        self.app = build_app(
            self.state,
            ScenarioManager(tmp_path / f"scenarios-{name}.json", self.state),
            auth_config=AuthConfig(enabled=True),
            jwt_keypair=keypair,
        )
        self.app.state.media_catalog_runtime = (self.index, None, SCOPE, USER_ID)
        self.app.state.media_index = self.index
        self.client = TestClient(self.app)
        self.keypair = keypair

    def headers(
        self, *, user_id: str = USER_ID, scopes: tuple[str, ...] = ("read", "write"),
    ) -> dict[str, str]:
        return {
            "Authorization": "Bearer " + create_jwt(
                self.keypair, list(scopes), subject=user_id,
            ),
        }

    def open(self, *, owner_id: str = OWNER_ID, headers=None, **overrides):
        body = {
            "offer_id": OFFER_ID,
            "owner_id": owner_id,
            "encoder_id": "encoder:nvenc-0",
            "destination_id": "destination:hdmi-1",
        }
        body.update(overrides)
        return self.client.post(
            "/api/v1/media/playback/open",
            json=body,
            headers=self.headers() if headers is None else headers,
        )

    def event(self, opened, *, headers=None, **overrides):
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
            "/api/v1/media/playback/event",
            json=body,
            headers=self.headers() if headers is None else headers,
        )

    def read(self, session_id: str, *, headers=None):
        return self.client.get(
            "/api/v1/media/playback",
            params={"session_id": session_id},
            headers=self.headers() if headers is None else headers,
        )


def _shared_env(tmp_path: Path, monkeypatch) -> Path:
    state_dir = tmp_path / "state"
    state_dir.mkdir(mode=0o700, exist_ok=True)
    os.chmod(state_dir, 0o700)
    playback_db = state_dir / "media-playback.sqlite"
    monkeypatch.setenv("OZMA_MEDIA_PLAYBACK_DB", str(playback_db))
    return playback_db


def _two_shared_apps(tmp_path: Path, monkeypatch):
    playback_db = _shared_env(tmp_path, monkeypatch)
    catalog = _RealCatalog(tmp_path / "catalog.sqlite")
    keypair = IdentityKeyPair.generate()
    app_a = _SharedApp(
        tmp_path, name="a", catalog=catalog, keypair=keypair,
        catalog_path=catalog.path,
    )
    app_b = _SharedApp(
        tmp_path, name="b", catalog=catalog, keypair=keypair,
        catalog_path=catalog.path,
    )
    assert isinstance(app_a.app.state.media_playback, SqlitePlaybackOwnerRegistry)
    assert isinstance(app_b.app.state.media_playback, SqlitePlaybackOwnerRegistry)
    return app_a, app_b, catalog, playback_db


def test_process_only_default_is_preserved_without_playback_db(tmp_path, monkeypatch):
    monkeypatch.delenv("OZMA_MEDIA_PLAYBACK_DB", raising=False)
    catalog = _RealCatalog(tmp_path / "catalog-default.sqlite")
    keypair = IdentityKeyPair.generate()
    app_a = _SharedApp(
        tmp_path, name="default-a", catalog=catalog, keypair=keypair,
        catalog_path=catalog.path,
    )
    app_b = _SharedApp(
        tmp_path, name="default-b", catalog=catalog, keypair=keypair,
        catalog_path=catalog.path,
    )
    assert type(app_a.app.state.media_playback) is PlaybackOwnerRegistry
    assert type(app_b.app.state.media_playback) is PlaybackOwnerRegistry
    opened_a = app_a.open()
    opened_b = app_b.open()
    assert opened_a.status_code == 200, opened_a.text
    assert opened_b.status_code == 200, opened_b.text
    assert opened_a.json()["session_id"] != opened_b.json()["session_id"]
    assert not (tmp_path / "state" / "media-playback.sqlite").exists()


def test_shared_playback_rejects_unsafe_or_colliding_database_paths(tmp_path, monkeypatch):
    catalog_path = tmp_path / "catalog.sqlite"
    catalog = _RealCatalog(catalog_path)
    keypair = IdentityKeyPair.generate()

    def build(name: str):
        state = AppState()
        return build_app(
            state,
            ScenarioManager(tmp_path / f"scenarios-{name}.json", state),
            auth_config=AuthConfig(enabled=True),
            jwt_keypair=keypair,
        )

    monkeypatch.setenv("OZMA_MEDIA_PLAYBACK_DB", "relative/playback.sqlite")
    with pytest.raises(ValueError, match="absolute"):
        build("relative")

    state_dir = tmp_path / "state"
    state_dir.mkdir(mode=0o700, exist_ok=True)
    os.chmod(state_dir, 0o700)
    victim = tmp_path / "victim.sqlite"
    victim.write_bytes(b"not-a-playback-store")
    os.chmod(victim, 0o600)
    symlink = state_dir / "playback-link.sqlite"
    symlink.symlink_to(victim)
    monkeypatch.setenv("OZMA_MEDIA_PLAYBACK_DB", str(symlink))
    with pytest.raises(ValueError, match="symlink"):
        build("symlink")

    wrong_mode = state_dir / "playback-open.sqlite"
    wrong_mode.write_bytes(b"existing")
    os.chmod(wrong_mode, 0o644)
    monkeypatch.setenv("OZMA_MEDIA_PLAYBACK_DB", str(wrong_mode))
    with pytest.raises(ValueError, match="private"):
        build("mode")

    # A path that is the media index must be refused before the backend could
    # open or overwrite the catalog database.
    monkeypatch.setenv("OZMA_MEDIA_PLAYBACK_DB", str(catalog_path))
    monkeypatch.setenv("OZMA_MEDIA_INDEX_PATH", str(catalog_path))
    with pytest.raises(ValueError, match="OZMA_MEDIA_INDEX_PATH"):
        build("collision")
    assert catalog.index.browse_page(SCOPE, limit=10).items

    # Sidecar collisions in either direction are rejected too, for both the
    # media index and the optional Jellyfin compatibility database.
    monkeypatch.delenv("OZMA_JELLYFIN_COMPAT_DB", raising=False)
    for index_path, playback_path in (
        (state_dir / "index.sqlite", state_dir / "index.sqlite-wal"),
        (state_dir / "index.sqlite-wal", state_dir / "index.sqlite"),
        (state_dir / "index.sqlite", state_dir / "index.sqlite-shm"),
    ):
        monkeypatch.setenv("OZMA_MEDIA_INDEX_PATH", str(index_path))
        monkeypatch.setenv("OZMA_MEDIA_PLAYBACK_DB", str(playback_path))
        with pytest.raises(ValueError, match="OZMA_MEDIA_INDEX_PATH"):
            build("index-sidecar")
    monkeypatch.delenv("OZMA_MEDIA_INDEX_PATH", raising=False)
    for compat_path, playback_path in (
        (state_dir / "compat.sqlite", state_dir / "compat.sqlite-journal"),
        (state_dir / "compat.sqlite-shm", state_dir / "compat.sqlite"),
    ):
        monkeypatch.setenv("OZMA_JELLYFIN_COMPAT_DB", str(compat_path))
        monkeypatch.setenv("OZMA_MEDIA_PLAYBACK_DB", str(playback_path))
        with pytest.raises(ValueError, match="OZMA_JELLYFIN_COMPAT_DB"):
            build("compat-sidecar")

    # A pre-existing unrelated private SQLite database must be rejected without
    # opening it in a way that changes bytes, mtime, schema or sidecars.
    unrelated_dir = tmp_path / "unrelated-state"
    unrelated_dir.mkdir(mode=0o700)
    os.chmod(unrelated_dir, 0o700)
    unrelated = unrelated_dir / "unrelated.sqlite"
    with sqlite3.connect(unrelated) as db:
        db.execute("CREATE TABLE unrelated (id INTEGER PRIMARY KEY, value TEXT NOT NULL)")
        db.execute("INSERT INTO unrelated(value) VALUES ('keep-me')")
    os.chmod(unrelated, 0o600)
    before_bytes = unrelated.read_bytes()
    before_mtime = unrelated.stat().st_mtime_ns
    before_entries = {entry.name for entry in unrelated_dir.iterdir()}
    monkeypatch.delenv("OZMA_MEDIA_INDEX_PATH", raising=False)
    monkeypatch.delenv("OZMA_JELLYFIN_COMPAT_DB", raising=False)
    monkeypatch.setenv("OZMA_MEDIA_PLAYBACK_DB", str(unrelated))
    with pytest.raises(ValueError, match="unrelated"):
        build("unrelated-sqlite")
    assert unrelated.read_bytes() == before_bytes
    assert unrelated.stat().st_mtime_ns == before_mtime
    assert {entry.name for entry in unrelated_dir.iterdir()} == before_entries
    with sqlite3.connect(f"{unrelated.as_uri()}?mode=ro&immutable=1", uri=True) as db:
        assert db.execute("SELECT value FROM unrelated").fetchone() == ("keep-me",)


def test_validate_playback_database_path_retries_unlinked_sidecar_snapshot(
    tmp_path, monkeypatch,
):
    from controller import media_playback_config as config
    from controller.media_playback_config import PlaybackDatabaseConfigError

    state_dir = tmp_path / "state"
    state_dir.mkdir(mode=0o700)
    os.chmod(state_dir, 0o700)
    playback_db = state_dir / "media-playback.sqlite"
    wal_path = Path(f"{playback_db}-wal")
    original_lstat = Path.lstat
    snapshots = [
        SimpleNamespace(st_mode=stat.S_IFREG | 0o600, st_nlink=0),
        FileNotFoundError(str(wal_path)),
    ]

    def racing_lstat(self):
        if self == wal_path and snapshots:
            snapshot = snapshots.pop(0)
            if isinstance(snapshot, BaseException):
                raise snapshot
            return snapshot
        return original_lstat(self)

    monkeypatch.setattr(Path, "lstat", racing_lstat)
    assert config.validate_playback_database_path(playback_db) == playback_db
    assert snapshots == []

    # A persistent zero-link snapshot is still refused, as are hard links and
    # symlinks, rather than being accepted as churn.
    monkeypatch.setattr(
        config, "_SIDECAR_LSTAT_RETRY_SECONDS", 0.0,
    )
    monkeypatch.setattr(
        Path, "lstat",
        lambda self: (
            SimpleNamespace(st_mode=stat.S_IFREG | 0o600, st_nlink=0)
            if self == wal_path else original_lstat(self)
        ),
    )
    with pytest.raises(PlaybackDatabaseConfigError, match="hard-linked"):
        config.validate_playback_database_path(playback_db)

    monkeypatch.setattr(Path, "lstat", original_lstat)
    wal_path.write_bytes(b"private")
    os.chmod(wal_path, 0o600)
    victim = tmp_path / "victim"
    victim.write_bytes(b"victim")
    os.chmod(victim, 0o600)
    hardlink = tmp_path / "victim-link"
    os.link(victim, hardlink)
    wal_path.unlink()
    os.link(victim, wal_path)
    with pytest.raises(PlaybackDatabaseConfigError, match="hard-linked"):
        config.validate_playback_database_path(playback_db)
    wal_path.unlink()
    hardlink.unlink()
    wal_path.symlink_to(victim)
    with pytest.raises(PlaybackDatabaseConfigError, match="non-symlink"):
        config.validate_playback_database_path(playback_db)


def test_cross_process_owner_conflict_read_close_and_replacement(tmp_path, monkeypatch):
    app_a, app_b, catalog, playback_db = _two_shared_apps(tmp_path, monkeypatch)
    opened = app_a.open()
    assert opened.status_code == 200, opened.text
    opened_body = opened.json()

    # A second controller process sees the live writer and refuses to reissue.
    conflict = app_b.open()
    assert conflict.status_code == 409
    assert opened_body["lease_token"] not in conflict.text

    # Observed state is readable from the other process without leaking token.
    observed_b = app_b.read(opened_body["session_id"])
    assert observed_b.status_code == 200, observed_b.text
    assert observed_b.json()["state"] == "opening"
    assert observed_b.json()["active"] is True
    assert opened_body["lease_token"] not in observed_b.text

    playing = app_a.event(opened_body, sequence=1, event="playing", position_ms=100)
    assert playing.status_code == 200, playing.text
    assert app_b.read(opened_body["session_id"]).json()["position_ms"] == 100

    # The lease is not tied to the process that issued it; the other process
    # can record a valid sequenced event and the first observes it.
    paused = app_b.event(opened_body, sequence=2, event="paused", position_ms=120)
    assert paused.status_code == 200, paused.text
    observed_a = app_a.read(opened_body["session_id"])
    assert observed_a.status_code == 200
    assert observed_a.json()["state"] == "paused"
    assert observed_a.json()["position_ms"] == 120

    closed = app_a.event(opened_body, sequence=3, event="closed", position_ms=130)
    assert closed.status_code == 200, closed.text
    closed_read = app_b.read(opened_body["session_id"])
    assert closed_read.status_code == 200
    assert closed_read.json()["state"] == "closed"
    assert closed_read.json()["active"] is False

    # Closing releases the owner slot across processes for a replacement.
    replacement = app_b.open()
    assert replacement.status_code == 200, replacement.text
    replacement_body = replacement.json()
    assert replacement_body["session_id"] != opened_body["session_id"]
    assert replacement_body["lease_token"] != opened_body["lease_token"]
    assert replacement_body["generation"] > opened_body["generation"]

    stale_event = app_a.event(opened_body, sequence=4, event="playing", position_ms=0)
    assert stale_event.status_code == 409
    assert opened_body["lease_token"] not in stale_event.text
    stale_read = app_b.read(opened_body["session_id"])
    assert stale_read.status_code == 409
    assert app_a.open().status_code == 409

    replacement_playing = app_a.event(
        replacement_body, sequence=1, event="playing", position_ms=500,
    )
    assert replacement_playing.status_code == 200, replacement_playing.text
    assert app_b.read(replacement_body["session_id"]).json()["position_ms"] == 500
    assert os.path.exists(playback_db)
    assert stat.S_IMODE(playback_db.stat().st_mode) & 0o077 == 0
    assert catalog.index.authorize_delivery_offer(SCOPE, OFFER_ID) is not None


def test_shared_playback_auth_denial_and_grant_revocation_replacement(
    tmp_path, monkeypatch,
):
    app_a, app_b, catalog, _playback_db = _two_shared_apps(tmp_path, monkeypatch)

    unauthenticated = app_b.client.post(
        "/api/v1/media/playback/open",
        json={
            "offer_id": OFFER_ID,
            "owner_id": OWNER_ID,
            "encoder_id": "encoder:a",
            "destination_id": "destination:a",
        },
    )
    assert unauthenticated.status_code == 401
    assert app_b.open(headers=app_b.headers(scopes=("read",))).status_code == 403
    assert app_b.open(headers=app_b.headers(user_id="user-2")).status_code == 403

    opened = app_a.open()
    assert opened.status_code == 200, opened.text
    opened_body = opened.json()
    assert app_a.read(
        opened_body["session_id"],
        headers=app_a.headers(scopes=("write",)),
    ).status_code == 403
    assert app_b.read(
        opened_body["session_id"],
        headers=app_b.headers(user_id="user-2", scopes=("read",)),
    ).status_code == 403

    # Revoking the exact grant in the shared SQLite catalog denies both
    # processes and invalidates the cross-process lease so a replacement can
    # open on a fresh grant without wedging the owner slot.
    now = datetime.now(timezone.utc)
    assert catalog.index.revoke_offer_grant(SCOPE, catalog.grant.grant_id, at=now)
    denied_event = app_b.event(opened_body, sequence=1, event="playing", position_ms=1)
    assert denied_event.status_code == 404
    assert opened_body["lease_token"] not in denied_event.text
    assert app_a.read(opened_body["session_id"]).status_code == 404

    fresh_grant = _grant(catalog.offer, "grant:shared:two", now)
    catalog.index.put_offer_grant(fresh_grant)
    replacement = app_b.open()
    assert replacement.status_code == 200, replacement.text
    replacement_body = replacement.json()
    assert replacement_body["generation"] > opened_body["generation"]
    assert replacement_body["session_id"] != opened_body["session_id"]

    stale_event = app_a.event(opened_body, sequence=2, event="closed", position_ms=2)
    assert stale_event.status_code == 409
    assert app_a.read(replacement_body["session_id"]).json()["active"] is True
    accepted = app_a.event(
        replacement_body, sequence=1, event="playing", position_ms=10,
    )
    assert accepted.status_code == 200, accepted.text


def test_shared_playback_rejects_revision_and_media_identity_changes(
    tmp_path, monkeypatch,
):
    app_a, app_b, catalog, _playback_db = _two_shared_apps(tmp_path, monkeypatch)
    opened = app_a.open()
    assert opened.status_code == 200, opened.text
    opened_body = opened.json()
    now = datetime.now(timezone.utc)

    # A new source revision for the same offer id makes the old serialized
    # binding stale across processes and releases the writer slot for a fresh
    # open on the exact new offer.
    later = now + timedelta(seconds=1)
    catalog.index.sync(
        "jellyfin",
        SCOPE,
        [ProviderMediaItem(
            provider="jellyfin",
            provider_item_id="jf-shared",
            principal_scope=SCOPE,
            title="Arrival",
            media_type="movie",
            source_revision="r2",
            provider_ids={"tmdb": "329865"},
            raw_reference={"Id": "jf-shared"},
            observed_at="2026-12-21T00:00:00Z",
        )],
        cursor="c2",
        completed=True,
        full_scan=True,
    )
    revision_offer = _offer(at=later, revision="r2")
    assert catalog.index.put_delivery_offer(revision_offer) is True
    stale_event = app_b.event(opened_body, sequence=1, event="playing", position_ms=1)
    assert stale_event.status_code == 409
    assert opened_body["lease_token"] not in stale_event.text
    stale_read = app_a.read(opened_body["session_id"])
    assert stale_read.status_code == 409
    assert opened_body["lease_token"] not in stale_read.text

    replacement = app_a.open()
    assert replacement.status_code == 200, replacement.text
    replacement_body = replacement.json()
    assert replacement_body["generation"] > opened_body["generation"]
    assert replacement_body["session_id"] != opened_body["session_id"]

    # Changing the provider media identity/edition while reusing the offer id
    # is also stale, not a match on offer_id alone.
    identity_at = later + timedelta(seconds=1)
    catalog.index.sync(
        "jellyfin",
        SCOPE,
        [ProviderMediaItem(
            provider="jellyfin",
            provider_item_id="jf-other",
            principal_scope=SCOPE,
            title="Arrival (other media)",
            media_type="movie",
            source_revision="r3",
            provider_ids={"tmdb": "329865"},
            raw_reference={"Id": "jf-other"},
            observed_at="2026-12-22T00:00:00Z",
        )],
        cursor="c3",
        completed=True,
        full_scan=True,
    )
    identity_offer = _offer(
        at=identity_at,
        revision="r3",
        edition_id="jellyfin:jf-other",
        provider_item_id="jf-other",
    )
    assert catalog.index.put_delivery_offer(identity_offer) is True
    identity_event = app_b.event(
        replacement_body, sequence=1, event="playing", position_ms=2,
    )
    assert identity_event.status_code == 409
    assert replacement_body["lease_token"] not in identity_event.text
    assert app_a.read(replacement_body["session_id"]).status_code == 409
    identity_replacement = app_a.open()
    assert identity_replacement.status_code == 200, identity_replacement.text
    assert identity_replacement.json()["generation"] > replacement_body["generation"]


def _tamper_offer_binding(db_path: Path, session_id: str, tamper: str) -> None:
    previous_umask = os.umask(0o077)
    try:
        with sqlite3.connect(db_path, timeout=10) as db:
            row = db.execute(
                "SELECT offer_binding FROM playback_owner_sessions WHERE session_id=?",
                (session_id,),
            ).fetchone()
            assert row is not None
            text = row[0]
            def without_pair(payload: dict, field: str) -> dict:
                items = payload["binding"][1]
                payload["binding"][1] = [
                    item for item in items
                    if not (
                        isinstance(item, list)
                        and len(item) == 2
                        and item[0] == "tuple"
                        and isinstance(item[1], list)
                        and len(item[1]) == 2
                        and item[1][0] == ["str", field]
                    )
                ]
                return payload

            if tamper == "missing_field":
                payload = without_pair(json.loads(text), "source_revision")
                updated = json.dumps(payload, separators=(",", ":"), ensure_ascii=True)
            elif tamper == "missing_media_identity":
                payload = without_pair(json.loads(text), "provider_item_id")
                updated = json.dumps(payload, separators=(",", ":"), ensure_ascii=True)
            elif tamper == "malformed_json":
                updated = "{not-json"
            else:
                raise AssertionError(tamper)
            db.execute(
                "UPDATE playback_owner_sessions SET offer_binding=? WHERE session_id=?",
                (updated, session_id),
            )
            db.commit()
    finally:
        os.umask(previous_umask)


@pytest.mark.parametrize(
    "tamper",
    ["missing_field", "missing_media_identity", "malformed_json"],
)
def test_missing_or_corrupt_serialized_binding_fails_closed(
    tmp_path, monkeypatch, tamper,
):
    app_a, app_b, _catalog, playback_db = _two_shared_apps(tmp_path, monkeypatch)
    opened = app_a.open()
    assert opened.status_code == 200, opened.text
    opened_body = opened.json()
    _tamper_offer_binding(playback_db, opened_body["session_id"], tamper)

    read = app_b.read(opened_body["session_id"])
    assert read.status_code == 503
    assert opened_body["lease_token"] not in read.text
    event = app_a.event(opened_body, sequence=1, event="playing", position_ms=5)
    assert event.status_code == 503
    assert opened_body["lease_token"] not in event.text
    conflict = app_b.open()
    assert conflict.status_code == 503
    assert opened_body["lease_token"] not in conflict.text


def test_shared_preflight_reads_uncheckpointed_wal_schema_without_modifying(tmp_path):
    state_dir = tmp_path / "wal-preflight"
    state_dir.mkdir(mode=0o700)
    os.chmod(state_dir, 0o700)
    playback_db = state_dir / "wal-new.sqlite"
    boot_epoch = BOOT_ID_PATH.read_text(encoding="ascii").strip()
    connection = sqlite3.connect(playback_db)
    try:
        connection.execute("PRAGMA journal_mode=WAL")
        connection.execute("PRAGMA wal_autocheckpoint=0")
        connection.execute("BEGIN IMMEDIATE")
        SqlitePlaybackOwnerRegistry._create_schema(connection, boot_epoch)
        connection.commit()
        wal_path = Path(f"{playback_db}-wal")
        assert wal_path.is_file() and wal_path.stat().st_size > 0

        immutable = sqlite3.connect(
            f"{playback_db.as_uri()}?mode=ro&immutable=1", uri=True,
        )
        try:
            visible = {
                row[0]
                for row in immutable.execute(
                    "SELECT name FROM sqlite_master "
                    "WHERE type='table' AND name NOT LIKE 'sqlite_%'"
                ).fetchall()
            }
        finally:
            immutable.close()
        assert visible != {"playback_owner_meta", "playback_owner_sessions"}
        for entry in state_dir.iterdir():
            if entry.is_file():
                os.chmod(entry, 0o600)

        before = {
            entry.name: (entry.read_bytes(), entry.stat().st_mtime_ns)
            for entry in state_dir.iterdir() if entry.is_file()
        }
        assert validate_playback_database_path(playback_db) == playback_db
        after = {
            entry.name: (entry.read_bytes(), entry.stat().st_mtime_ns)
            for entry in state_dir.iterdir() if entry.is_file()
        }
        assert after == before
    finally:
        connection.close()


def test_two_apps_concurrent_startup_and_operations_while_wal_active(
    tmp_path, monkeypatch,
):
    playback_db = _shared_env(tmp_path, monkeypatch)
    catalog = _RealCatalog(tmp_path / "catalog.sqlite")
    keypair = IdentityKeyPair.generate()
    barrier = threading.Barrier(2)
    apps: dict[str, _SharedApp] = {}
    errors: list[BaseException] = []

    def build(name: str) -> None:
        try:
            barrier.wait(timeout=10)
            apps[name] = _SharedApp(
                tmp_path,
                name=name,
                catalog=catalog,
                keypair=keypair,
                catalog_path=catalog.path,
            )
        except BaseException as exc:  # pragma: no cover - surfaced below
            errors.append(exc)

    threads = [
        threading.Thread(target=build, args=(name,))
        for name in ("concurrent-a", "concurrent-b")
    ]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=30)
    assert not any(thread.is_alive() for thread in threads)
    assert not errors
    app_a = apps["concurrent-a"]
    app_b = apps["concurrent-b"]
    assert isinstance(app_a.app.state.media_playback, SqlitePlaybackOwnerRegistry)
    assert isinstance(app_b.app.state.media_playback, SqlitePlaybackOwnerRegistry)

    # Hold a read transaction so session writes remain in an active WAL while
    # both apps perform owner conflict, read, and close operations.
    with sqlite3.connect(playback_db, timeout=10) as wal_guard:
        wal_guard.execute("BEGIN")
        wal_guard.execute("SELECT COUNT(*) FROM playback_owner_sessions").fetchone()
        opened = app_a.open()
        assert opened.status_code == 200, opened.text
        opened_body = opened.json()
        assert Path(f"{playback_db}-wal").is_file()
        conflict = app_b.open()
        assert conflict.status_code == 409
        observed = app_b.read(opened_body["session_id"])
        assert observed.status_code == 200
        assert observed.json()["active"] is True
        closed = app_a.event(
            opened_body, sequence=1, event="closed", position_ms=10,
        )
        assert closed.status_code == 200, closed.text
        replacement = app_b.open()
        assert replacement.status_code == 200, replacement.text
        assert replacement.json()["generation"] > opened_body["generation"]


def test_setup_shared_playback_writes_private_state_database_and_validates(tmp_path):
    service = _load_service_module()
    root = tmp_path / "media-service"
    port = _free_port()
    result = service.setup_service(root, port=port, shared_playback=True)
    assert result["ok"] is True
    assert result["config"]["shared_playback_enabled"] is True
    playback_db = root / "state" / "media-playback.sqlite"
    assert result["config"]["media_playback_db"] == str(playback_db)
    env = service._read_env_file(root / "media.env")
    assert env["OZMA_MEDIA_PLAYBACK_DB"] == str(playback_db)
    assert stat.S_IMODE(root.stat().st_mode) == 0o700
    assert stat.S_IMODE((root / "state").stat().st_mode) == 0o700
    assert not playback_db.exists()
    validation = service.validate_service(root)
    assert validation["ok"] is True, validation
    assert {check["name"]: check["ok"] for check in validation["checks"]}[
        "shared_playback_config"
    ] is True

    original = (root / "media.env").read_text(encoding="utf-8")

    def rewrite_and_validate(replacement: str) -> dict:
        (root / "media.env").write_text(
            original.replace(
                f"OZMA_MEDIA_PLAYBACK_DB={playback_db}",
                f"OZMA_MEDIA_PLAYBACK_DB={replacement}",
            ),
            encoding="utf-8",
        )
        os.chmod(root / "media.env", 0o600)
        result = service.validate_service(root)
        (root / "media.env").write_text(original, encoding="utf-8")
        os.chmod(root / "media.env", 0o600)
        return result

    relative = rewrite_and_validate("relative/playback.sqlite")
    assert relative["ok"] is False
    assert {c["name"]: c["ok"] for c in relative["checks"]}["shared_playback_config"] is False

    collision = rewrite_and_validate(str(root / "state" / "media-index.sqlite"))
    assert collision["ok"] is False
    assert {c["name"]: c["ok"] for c in collision["checks"]}["shared_playback_config"] is False

    live = rewrite_and_validate("/var/lib/ozma/playback.sqlite")
    assert live["ok"] is False
    assert {c["name"]: c["ok"] for c in live["checks"]}["shared_playback_config"] is False

    # Symlinks and non-private files are refused without touching the target.
    victim = tmp_path / "victim.sqlite"
    victim.write_bytes(b"keep-me")
    os.chmod(victim, 0o600)
    playback_db.symlink_to(victim)
    validation = service.validate_service(root)
    assert validation["ok"] is False
    assert {c["name"]: c["ok"] for c in validation["checks"]}["shared_playback_config"] is False
    with pytest.raises(service.ServiceError):
        service.setup_service(root, port=port, shared_playback=True, force=True)
    assert victim.read_bytes() == b"keep-me"
    playback_db.unlink()

    wrong_mode = root / "state" / "media-playback.sqlite"
    wrong_mode.write_bytes(b"existing")
    os.chmod(wrong_mode, 0o644)
    validation = service.validate_service(root)
    assert validation["ok"] is False
    assert {c["name"]: c["ok"] for c in validation["checks"]}["shared_playback_config"] is False


def test_setup_shared_playback_refuses_unrelated_existing_database(tmp_path):
    service = _load_service_module()
    root = tmp_path / "media-service-unrelated"
    (root / "state").mkdir(parents=True)
    os.chmod(root, 0o700)
    os.chmod(root / "state", 0o700)
    playback_db = root / "state" / "media-playback.sqlite"
    with sqlite3.connect(playback_db) as db:
        db.execute("CREATE TABLE unrelated (id INTEGER PRIMARY KEY)")
        db.execute("INSERT INTO unrelated(id) VALUES (7)")
    os.chmod(playback_db, 0o600)
    before_bytes = playback_db.read_bytes()
    before_mtime = playback_db.stat().st_mtime_ns

    with pytest.raises(service.ServiceError, match="unrelated"):
        service.setup_service(root, port=_free_port(), shared_playback=True)
    assert playback_db.read_bytes() == before_bytes
    assert playback_db.stat().st_mtime_ns == before_mtime
    assert not (root / "media.env").exists()

    # Validation also fails closed and the setup test root's unrelated file is
    # still untouched after validation.
    valid_root, port, _result = _setup_shared_root(tmp_path / "valid-root")
    env_path = valid_root / "media.env"
    original = env_path.read_text(encoding="utf-8")
    target = valid_root / "state" / "media-playback.sqlite"
    with sqlite3.connect(target) as db:
        db.execute("CREATE TABLE unrelated (id INTEGER PRIMARY KEY)")
    os.chmod(target, 0o600)
    target_bytes = target.read_bytes()
    validation = service.validate_service(valid_root)
    assert validation["ok"] is False
    assert {c["name"]: c["ok"] for c in validation["checks"]}["shared_playback_config"] is False
    assert target.read_bytes() == target_bytes
    # Rewriting the env with sidecar collisions also fails validation.
    for sidecar_path in (
        valid_root / "state" / "media-index.sqlite-wal",
        valid_root / "state" / "media-index.sqlite-shm",
    ):
        env_path.write_text(
            original.replace(
                f"OZMA_MEDIA_PLAYBACK_DB={target}",
                f"OZMA_MEDIA_PLAYBACK_DB={sidecar_path}",
            ),
            encoding="utf-8",
        )
        os.chmod(env_path, 0o600)
        result = service.validate_service(valid_root)
        assert result["ok"] is False
        assert {c["name"]: c["ok"] for c in result["checks"]}["shared_playback_config"] is False
    env_path.write_text(
        original.rstrip("\n")
        + f"\nOZMA_JELLYFIN_COMPAT_DB={target}-wal\n",
        encoding="utf-8",
    )
    os.chmod(env_path, 0o600)
    result = service.validate_service(valid_root)
    assert result["ok"] is False
    assert {c["name"]: c["ok"] for c in result["checks"]}["shared_playback_config"] is False
    env_path.write_text(original, encoding="utf-8")
    os.chmod(env_path, 0o600)


def _setup_shared_root(root: Path):
    service = _load_service_module()
    port = _free_port()
    result = service.setup_service(root, port=port, shared_playback=True)
    return root, port, result


def test_packaged_service_shared_playback_restart_and_fresh_auth(tmp_path):
    service = _load_service_module()
    root = tmp_path / "packaged-shared-playback"
    port = _free_port()
    completed = subprocess.run(
        [
            sys.executable,
            str(REPO_ROOT / "scripts" / "ozma_media_service.py"),
            "setup", "--root", str(root), "--port", str(port),
            "--shared-playback",
        ],
        capture_output=True, text=True, timeout=30,
    )
    assert completed.returncode == 0, completed.stderr
    setup_result = json.loads(completed.stdout)
    assert setup_result["ok"] is True
    assert setup_result["config"]["shared_playback_enabled"] is True
    env = service._read_env_file(root / "media.env")
    playback_db = root / "state" / "media-playback.sqlite"
    assert env["OZMA_MEDIA_PLAYBACK_DB"] == str(playback_db)
    assert not playback_db.exists()
    validation = service.validate_service(root)
    assert validation["ok"] is True, validation

    catalog = _RealCatalog(
        root / "state" / "media-index.sqlite",
        scope=env["OZMA_MEDIA_PRINCIPAL_SCOPE"],
    )
    assert catalog.index.browse_page(env["OZMA_MEDIA_PRINCIPAL_SCOPE"], limit=10).items
    origin = f"http://127.0.0.1:{port}"
    login_payload = {
        "username": env["OZMA_MEDIA_SERVICE_LOGIN_USERNAME"],
        "password": env["OZMA_MEDIA_SERVICE_LOGIN_PASSWORD"],
    }
    open_body = {
        "offer_id": OFFER_ID,
        "owner_id": OWNER_ID,
        "encoder_id": "encoder:nvenc-0",
        "destination_id": "destination:hdmi-1",
    }

    started = service.start_service(root, timeout=45)
    assert started["ok"] is True, started
    try:
        with httpx.Client(timeout=20, trust_env=False, follow_redirects=False) as client:
            first_login = client.post(origin + "/api/v1/auth/token", json=login_payload)
            assert first_login.status_code == 200, first_login.text
            first_headers = {
                "Authorization": f"Bearer {first_login.json()['token']}",
            }
            me = client.get(origin + "/api/v1/users/me", headers=first_headers)
            assert me.status_code == 200
            assert me.json()["id"] == env["OZMA_MEDIA_PRINCIPAL_USER_ID"]

            opened = client.post(
                origin + "/api/v1/media/playback/open",
                json=open_body, headers=first_headers,
            )
            assert opened.status_code == 200, opened.text
            opened_body = opened.json()
            playing = client.post(
                origin + "/api/v1/media/playback/event",
                json={
                    "session_id": opened_body["session_id"],
                    "generation": opened_body["generation"],
                    "lease_token": opened_body["lease_token"],
                    "sequence": 1,
                    "event": "playing",
                    "position_ms": 4200,
                },
                headers=first_headers,
            )
            assert playing.status_code == 200, playing.text
            assert playback_db.is_file()
            assert stat.S_IMODE(playback_db.stat().st_mode) & 0o077 == 0
            for suffix in ("-wal", "-shm", "-journal"):
                sidecar = Path(f"{playback_db}{suffix}")
                if sidecar.exists():
                    assert stat.S_IMODE(sidecar.stat().st_mode) & 0o077 == 0

        restarted = service.restart_service(root, timeout=45)
        assert restarted["ok"] is True, restarted
        assert restarted["running"] is True
        assert service.validate_service(root)["ok"] is True

        with httpx.Client(timeout=20, trust_env=False, follow_redirects=False) as client:
            fresh_login = client.post(origin + "/api/v1/auth/token", json=login_payload)
            assert fresh_login.status_code == 200, fresh_login.text
            fresh_headers = {
                "Authorization": f"Bearer {fresh_login.json()['token']}",
            }
            me = client.get(origin + "/api/v1/users/me", headers=fresh_headers)
            assert me.status_code == 200
            assert me.json()["id"] == env["OZMA_MEDIA_PRINCIPAL_USER_ID"]

            # Shared SQLite playback ownership survived the packaged service
            # restart: the old session is readable and still blocks a second
            # writer for the same owner.
            observed = client.get(
                origin + "/api/v1/media/playback",
                params={"session_id": opened_body["session_id"]},
                headers=fresh_headers,
            )
            assert observed.status_code == 200, observed.text
            assert observed.json()["state"] == "playing"
            assert observed.json()["position_ms"] == 4200
            assert opened_body["lease_token"] not in observed.text
            conflict = client.post(
                origin + "/api/v1/media/playback/open",
                json=open_body, headers=fresh_headers,
            )
            assert conflict.status_code == 409
            assert opened_body["lease_token"] not in conflict.text

            closed = client.post(
                origin + "/api/v1/media/playback/event",
                json={
                    "session_id": opened_body["session_id"],
                    "generation": opened_body["generation"],
                    "lease_token": opened_body["lease_token"],
                    "sequence": 2,
                    "event": "closed",
                    "position_ms": 4300,
                },
                headers=fresh_headers,
            )
            assert closed.status_code == 200, closed.text
            replacement = client.post(
                origin + "/api/v1/media/playback/open",
                json=open_body, headers=fresh_headers,
            )
            assert replacement.status_code == 200, replacement.text
            assert replacement.json()["generation"] > opened_body["generation"]
    finally:
        stopped = service.stop_service(root, timeout=10)
    assert stopped["ok"] is True


def test_setup_shared_playback_rejects_compat_database_collision(tmp_path):
    service = _load_service_module()
    root = tmp_path / "media-service-collision"
    playback_db = root / "state" / "media-playback.sqlite"
    with pytest.raises(service.ServiceError, match="must not reuse"):
        service.setup_service(
            root, port=_free_port(), shared_playback=True,
            jellyfin_compat=True, jellyfin_compat_db=str(playback_db),
        )
    assert not (root / "media.env").exists()
