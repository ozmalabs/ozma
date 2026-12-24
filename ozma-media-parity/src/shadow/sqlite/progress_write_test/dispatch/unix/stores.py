# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Populate only the test's newly created, private four-store workspace."""
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[7]))
from controller.jellyfin_compat import JellyfinCompatibilityRuntime
from controller.media_hls import inspect_published_hls_vod

root = Path.cwd()
assert root.stat().st_mode & 0o077 == 0
assert all(not any((root / name).iterdir()) for name in ('compat', 'hls'))
os.umask(0o077)
compat = JellyfinCompatibilityRuntime(user_manager=None, database_path=root / 'compat/compat.sqlite')
item = compat.compat_item_id('alice', 'local', 'jellyfin', 'screen')
assert compat.resolve_compat_item_id('alice', 'local', item) == ('jellyfin', 'screen')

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
