# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Private source and Python payload oracle for the synchronous POST test."""
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys

root = Path.cwd()
assert root.stat().st_mode & 0o077 == 0
os.umask(0o077)
sys.path.insert(0, str(Path(__file__).resolve().parents[8]))
from controller.media_index import MediaIndex
from controller.media_hls import inspect_published_hls_vod
from controller.media_hls_jobs import hls_session_payload

scope = 'viewer:fixture-user-1'
if len(sys.argv) == 2:
    session = MediaIndex(root / 'index/native.sqlite').get_hls_session(sys.argv[1], scope)
    variants = inspect_published_hls_vod(session.package_root, expected_total_bytes=session.total_bytes)
    print(json.dumps(hls_session_payload(session, variants)))
    sys.exit()

source = root / 'compat/source/prepare.mp4'
subprocess.run(['ffmpeg', '-nostdin', '-v', 'error', '-f', 'lavfi', '-i',
                'testsrc2=size=320x240:rate=30', '-f', 'lavfi', '-i', 'sine=frequency=440',
                '-t', '2', '-threads', '1', '-c:v', 'libx264', '-preset', 'ultrafast',
                '-c:a', 'aac', '-movflags', '+faststart', str(source)], check=True, timeout=15)
assert 0 < source.stat().st_size <= 1024**2
with sqlite3.connect('file:index/native.sqlite?mode=rw', uri=True) as db:
    # Keep the inspected A package; retire the two invalid session fixtures.
    db.execute('DELETE FROM media_hls_sessions WHERE session_id IN (?,?)', ('b'*32, 'c'*32))
    db.execute('CREATE TABLE fixture_hls_pins(session_id TEXT PRIMARY KEY, pins TEXT NOT NULL)')
    db.execute('''CREATE TABLE fixture_hls_reservation(
        slot INTEGER PRIMARY KEY CHECK(slot=1), session_id TEXT UNIQUE NOT NULL,
        generation INTEGER NOT NULL, seal TEXT NOT NULL)''')
    key = (scope, 'offer:fixture:fx-zero')
    where = ' WHERE principal_scope=? AND offer_id=?'
    offer = json.loads(db.execute('SELECT payload FROM media_delivery_offers' + where, key).fetchone()[0])
    offer.update(width=320, height=240, rendition_id='h264-240p')
    offer['verified_readiness_evidence'].update(width=320, height=240,
        content_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
        destination_path_sha256=hashlib.sha256(os.fsencode(source)).hexdigest())
    db.execute('UPDATE media_delivery_offers SET payload=?' + where,
               (json.dumps(offer, sort_keys=True, separators=(',', ':')), *key))
(root / 'private/hls-preparation').touch(exist_ok=False)
