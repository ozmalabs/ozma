# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Add compatibility VOD to the existing private worker stores."""
from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[7]))
from controller.delivery_offers import DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness
from controller.jellyfin_compat import JellyfinCompatibilityRuntime
from controller.media_hls import inspect_published_hls_vod, package_hls_vod
from controller.media_index import MediaIndex, ProviderMediaItem

root = Path.cwd()
os.umask(0o077)
assert not sys.argv[1:]
for name in ('', 'private', 'compat', 'index', 'registry', 'hls'):
    path = root / name
    assert path.resolve() == path and path.is_dir() and path.stat().st_mode & 0o077 == 0
run = secrets.token_hex(32)
viewer = 'edge'
scope = 'viewer:edge'
with sqlite3.connect('file:compat/compat.sqlite?mode=rw', uri=True) as auth, \
        sqlite3.connect('file:index/native.sqlite?mode=rw', uri=True) as db:
    assert auth.execute('SELECT count(*) FROM ozma_parity_authenticated_fixture').fetchone() == (2,)
    assert db.execute('SELECT count(*) FROM media_hls_sessions WHERE session_id=?', ('a' * 32,)).fetchone() == (1,)
    db.execute('CREATE TABLE ozma_parity_authenticated_fixture(run_id TEXT PRIMARY KEY,viewer TEXT NOT NULL)')
    for conn in (auth, db):
        conn.execute('INSERT INTO ozma_parity_authenticated_fixture VALUES(?,?)', (run, viewer))
    auth.execute('CREATE TABLE ozma_parity_pending_hls(play TEXT PRIMARY KEY,hls TEXT UNIQUE NOT NULL)')
    db.execute('CREATE TABLE ozma_parity_packages(play TEXT PRIMARY KEY,hls TEXT UNIQUE NOT NULL, '
               'dev INTEGER,ino INTEGER,retired INTEGER DEFAULT 0,manifest TEXT)')
    db.execute('CREATE TABLE ozma_parity_schedule(singleton INTEGER PRIMARY KEY,next_tick INTEGER NOT NULL)')
    db.execute('INSERT INTO ozma_parity_schedule VALUES(1,0)')

compat = JellyfinCompatibilityRuntime(user_manager=None, database_path=root / 'compat/compat.sqlite')
item = compat.compat_item_id(viewer, scope, 'jellyfin', 'movie')
index = MediaIndex(root / 'index/native.sqlite')
index.sync('jellyfin', scope, [ProviderMediaItem(
    'jellyfin', 'movie', scope, 'Sample', 'movie', 'rev', {}, provider_ids={'tmdb': '123'},
)], completed=True, cursor='expiry')
identity = index.get_catalog_item(scope, 'jellyfin', 'movie')['media_identity']
source = root / 'compat/source/expiry.mp4'
subprocess.run(['ffmpeg', '-nostdin', '-loglevel', 'error', '-f', 'lavfi',
                '-i', 'testsrc2=size=640x360:rate=24', '-f', 'lavfi',
                '-i', 'sine=frequency=440:sample_rate=48000', '-t', '2.5',
                '-c:v', 'libx264', '-threads', '2', '-c:a', 'aac', str(source)],
               check=True, timeout=30)
now = datetime.now(timezone.utc)
deadline = now.replace(microsecond=0) + timedelta(hours=1)
digest = hashlib.sha256(source.read_bytes()).hexdigest()
evidence = OfferEvidence(
    kind=OfferEvidenceKind.destination_readback, source_revision='rev', observed_at=now,
    reference='expiry', provider_item_id='movie', width=640, height=360, video_codec='h264',
    content_sha256=digest, destination_path_sha256=hashlib.sha256(os.fsencode(source)).hexdigest(),
)
assert index.put_delivery_offer(DeliveryOffer(
    offer_id='offer', work_id=identity['work_id'], edition_id=identity['edition_id'],
    rendition_id='source', provider='jellyfin', provider_item_id='movie', principal_scope=scope,
    source_revision='rev', readiness=OfferReadiness.ready, observed_at=now,
    width=640, height=360, video_codec='h264', verified_readiness_evidence=evidence,
))
index.put_offer_grant(OfferGrant(grant_id='grant', offer_id='offer', principal_scope=scope,
                                 permissions=frozenset({'playback.read'})))
result = dict(run=run, viewer=viewer, item=item, deadline=int(deadline.timestamp()))
with TemporaryDirectory(dir=root / 'private') as staging:
    vod = package_hls_vod(source, expected_source_sha256=digest, source_revision='rev',
                          staging_root=Path(staging), segment_seconds=1, maximum_variants=1,
                          maximum_output_bytes=4 * 1024**2, minimum_free_bytes=0, timeout_seconds=30)
    assert len(vod.variants) == 1 and vod.variants[0].segment_count >= 2
    for key, offset in [('hls', 0), ('retained', 0), ('future', 600)]:
        result[key] = session = secrets.token_hex(16)
        path = root / 'hls' / session
        index.reserve_hls_session(session, scope, 'offer', 'grant', path, reserved_bytes=4 * 1024**2,
                                  expires_at=deadline + timedelta(seconds=offset),
                                  maximum_scope_sessions=3, maximum_global_sessions=16)
        shutil.copytree(vod.root, path)
        inspect_published_hls_vod(path, expected_total_bytes=vod.total_bytes)
        index.publish_hls_session(session, total_bytes=vod.total_bytes)
        manifest = json.dumps({str(p.relative_to(path)): [p.stat().st_dev, p.stat().st_ino,
            hashlib.sha256(p.read_bytes()).hexdigest() if p.is_file() else None] for p in path.rglob('*')})
        with db:
            db.execute('INSERT INTO ozma_parity_packages(hls,dev,ino,manifest) VALUES(?,?,?,?)',
                       (session, path.stat().st_dev, path.stat().st_ino, manifest))
json.dump(result, sys.stdout)
