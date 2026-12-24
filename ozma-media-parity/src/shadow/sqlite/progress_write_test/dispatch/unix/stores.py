# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Populate only the test's newly created, private four-store workspace."""
import hashlib
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[7]))
from controller.jellyfin_compat import JellyfinCompatibilityRuntime
from controller.media_hls import inspect_published_hls_vod
from controller.delivery_offers import DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness
from controller.media_index import MediaIndex, ProviderMediaItem

root = Path.cwd()
assert root.stat().st_mode & 0o077 == 0
assert all(not any((root / name).iterdir()) for name in ('compat', 'hls'))
os.umask(0o077)
compat = JellyfinCompatibilityRuntime(user_manager=None, database_path=root / 'compat/compat.sqlite')
item = compat.compat_item_id('alice', 'local', 'jellyfin', 'screen')
assert compat.resolve_compat_item_id('alice', 'local', item) == ('jellyfin', 'screen')

# DirectStream uses fixed relative names. SQLite resolves the catalog alias to
# the same index file (including its journal); there is no second catalog copy.
base = root / 'compat'
(base / 'catalog.sqlite').symlink_to(root / 'index/native.sqlite')
(base / 'source').mkdir(mode=0o700)
source = base / 'source/sample.mp4'
if sys.argv[1:] == ['large-direct']:
    subprocess.run([
        'ffmpeg', '-nostdin', '-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=640x360:rate=30',
        '-t', '18', '-threads', '1', '-c:v', 'libx264', '-preset', 'ultrafast', '-crf', '12',
        '-movflags', '+faststart', str(source),
    ], check=True, timeout=30)
    assert 6 * 1024**2 < source.stat().st_size <= 16 * 1024**2
else:
    assert not sys.argv[1:]
    source.write_bytes(b'0123456789abcdef')
scope = 'viewer:direct'
compat.compat_item_id('alice', scope, 'jellyfin', 'movie')
index = MediaIndex(root / 'index/native.sqlite')
index.sync('jellyfin', scope, [ProviderMediaItem(
    'jellyfin', 'movie', scope, 'Sample', 'movie', 'rev', {}, provider_ids={'tmdb': '123'},
)], completed=True, cursor='direct')
identity = index.get_catalog_item(scope, 'jellyfin', 'movie')['media_identity']
now = datetime.now(timezone.utc)
evidence = OfferEvidence(
    kind=OfferEvidenceKind.destination_readback, source_revision='rev', observed_at=now,
    reference='local-sample', provider_item_id='movie', width=640, height=360, video_codec='h264',
    content_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
    destination_path_sha256=hashlib.sha256(os.fsencode(source)).hexdigest(),
)
assert index.put_delivery_offer(DeliveryOffer(
    offer_id='direct', work_id=identity['work_id'], edition_id=identity['edition_id'],
    rendition_id='source', provider='jellyfin', provider_item_id='movie', principal_scope=scope,
    source_revision='rev', readiness=OfferReadiness.ready, observed_at=now,
    width=640, height=360, video_codec='h264', verified_readiness_evidence=evidence,
))
index.put_offer_grant(OfferGrant(grant_id='direct-grant', offer_id='direct', principal_scope=scope,
                                 permissions=frozenset({'playback.read'})))

# Replace the fixture's deleted temporary path with a real private VOD package.
session = 'a' * 32
package = root / 'hls' / session
variant = package / '240p'
variant.mkdir(parents=True)
subprocess.run([
    'ffmpeg', '-nostdin', '-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=320x240:rate=30',
    '-t', '1', '-threads', '1', '-c:v', 'libx264', '-preset', 'ultrafast', '-f', 'hls',
    '-hls_playlist_type', 'vod', '-hls_flags', 'independent_segments',
    '-hls_segment_filename', 'segment_%05d.ts', 'index.m3u8',
], cwd=variant, check=True, timeout=20)
(package / 'master.m3u8').write_text('#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=400000\n240p/index.m3u8\n')
size = sum(p.stat().st_size for p in package.rglob('*') if p.is_file())
assert len(inspect_published_hls_vod(package, expected_total_bytes=size)) == 1
block = 16 * 1024
assert 4 * block < (variant / 'segment_00000.ts').stat().st_size <= 1024 * 1024
pins = {}
for path in package.rglob('*'):
    if path.is_file():
        with path.open('rb') as asset:
            pins[path.relative_to(package).as_posix()] = [
                hashlib.sha256(chunk).hexdigest() for chunk in iter(lambda: asset.read(block), b'')
            ]
(root / 'private/hls-digests.json').write_text(json.dumps(pins))
with sqlite3.connect('file:index/native.sqlite?mode=rw', uri=True) as db:
    updated = db.execute("UPDATE media_hls_sessions SET package_root=?,total_bytes=?,reserved_bytes=? "
                         "WHERE session_id=? AND state='ready'", (str(package), size, size, session))
    assert updated.rowcount == 1
