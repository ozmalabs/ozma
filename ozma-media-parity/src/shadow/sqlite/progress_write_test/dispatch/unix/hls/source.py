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
from controller.media_hls import inspect_published_hls_vod, hls_subtitle_burn_in_support
from controller.routing.probe import probe_local_file
from controller.media_hls_jobs import hls_session_payload

scope = 'viewer:fixture-user-1'
dual = sys.argv[1:] == ['dual']
if len(sys.argv) == 2 and not dual:
    if sys.argv[1] == 'tracks':
        sys.path.insert(0, str(Path(__file__).resolve().parents[7] / 'scripts'))
        from shadow_controller_capture import ControllerHarness, IdentityKeyPair, SEED
        source = root / 'compat/source/prepare.mp4'
        os.environ['OZMA_MEDIA_SOURCE_ROOTS'] = json.dumps([str(source.parent)])
        harness = ControllerHarness(root / 'private', root / 'index/native.sqlite',
                                    IdentityKeyPair.from_seed(SEED), 'tracks')
        class Adapter:
            async def resolve_local_item_path(self, *, item_id, allowed_roots):
                assert source.parent in allowed_roots
                return source
        harness.app.state.media_catalog_runtime = (harness.index, Adapter(), scope, 'fixture-user-1')
        response = harness.client.get('/api/v1/media/offers/offer%3Afixture%3Afx-zero/tracks',
                                      headers=harness.auth()['headers'])
        assert response.status_code == 200, response.text
        print(json.dumps(response.json()))
        sys.exit()
    index = MediaIndex(root / 'index/native.sqlite')
    if sys.argv[1] == 'lookup':
        offer, grant = index.authorize_delivery_offer(scope, 'offer:fixture:fx-zero')
        def lookup(options):
            match = index.find_reusable_hls_session(
                scope, offer.offer_id, grant.grant_id,
                options.get('audio_stream_index'), options.get('subtitle_stream_index'))
            return match.session_id if match else None
        print(json.dumps([lookup(options) for options in (
            {}, {'audio_stream_index': None}, {'audio_stream_index': 1},
            {'audio_stream_index': 2}, {'audio_stream_index': 1, 'subtitle_stream_index': 3})]))
        sys.exit()
    session = index.get_hls_session(sys.argv[1], scope)
    variants = inspect_published_hls_vod(session.package_root, expected_total_bytes=session.total_bytes)
    print(json.dumps(hls_session_payload(session, variants)))
    sys.exit()

source = root / 'compat/source/prepare.mp4'
width, height = (640, 360) if dual else (320, 240)
captions = root / 'private/fixture.srt'
captions.write_text('1\n00:00:00,400 --> 00:00:01,600\nOZMA TRACK THREE\n\n')
if dual:
    captions.write_text('1\n00:00:03,400 --> 00:00:04,600\nFIRST SWITCH\n\n'
                        '2\n00:00:07,400 --> 00:00:08,600\nSECOND SWITCH\n\n')
subprocess.run(['ffmpeg', '-nostdin', '-v', 'error', '-f', 'lavfi', '-i',
                f'color=black:size={width}x{height}:rate=30', '-f', 'lavfi', '-i', 'sine=frequency=440',
                '-f', 'lavfi', '-i', 'sine=frequency=880', '-i', str(captions),
                '-map', '0:v:0', '-map', '1:a:0', '-map', '2:a:0', '-map', '3:s:0',
                '-metadata:s:a:0', 'language=eng', '-metadata:s:a:1', 'language=fra',
                '-metadata:s:s:0', 'language=spa', '-c:s', 'mov_text',
                '-color_primaries', 'bt709', '-color_trc', 'bt709', '-colorspace', 'bt709',
                '-t', '10' if dual else '2', '-threads', '1', '-c:v', 'libx264', '-preset', 'ultrafast',
                '-c:a', 'aac', '-movflags', '+faststart', str(source)], check=True, timeout=15)
assert 0 < source.stat().st_size <= 1024**2
probe = probe_local_file(source)
assert [(t.stream_index, t.language) for t in probe.audio_tracks] == [(1, 'eng'), (2, 'fra')]
subtitle, = probe.subtitle_tracks
assert (subtitle.stream_index, subtitle.language, subtitle.kind) == (3, 'spa', 'text')
assert hls_subtitle_burn_in_support(probe.video, subtitle) == (True, None)
if dual:
    from controller.media_hls import package_hls_vod
    reference = root / 'private/reference'
    reference.mkdir(mode=0o700)
    package = package_hls_vod(source, expected_source_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
        source_revision='fixture', staging_root=reference, maximum_variants=2,
        maximum_output_bytes=1024**2, minimum_free_bytes=0, audio_stream_index=2, subtitle_stream_index=3)
    oracle = {name: (package.root / name).read_text() for name in
              ('master.m3u8', '360p/index.m3u8', '240p/index.m3u8')}
    for variant in ('360p', '240p'):
        frames = subprocess.check_output(['ffmpeg', '-nostdin', '-v', 'error', '-xerror',
            '-threads', '1', '-i', str(package.root / variant / 'index.m3u8'),
            '-vf', 'scale=320:180', '-pix_fmt', 'gray', '-threads', '1',
            '-frames:v', '300', '-f', 'rawvideo', 'pipe:1'], timeout=15)
        size = 320 * 180
        assert len(frames) == size * 300
        oracle[variant] = [max(frames[i:i+size]) > 128 for i in range(0, len(frames), size)]
    print(json.dumps(oracle))
with sqlite3.connect('file:index/native.sqlite?mode=rw', uri=True) as db:
    # Keep the inspected A package; retire the two invalid session fixtures.
    db.execute('DELETE FROM media_hls_sessions WHERE session_id IN (?,?)', ('b'*32, 'c'*32))
    db.execute('''CREATE TABLE fixture_hls_pins(session_id TEXT PRIMARY KEY, pins TEXT NOT NULL,
                  selected_audio INTEGER NOT NULL, selected_subtitle INTEGER)''')
    db.execute('''CREATE TABLE fixture_hls_reservation(
        slot INTEGER PRIMARY KEY CHECK(slot=1), session_id TEXT UNIQUE NOT NULL,
        generation INTEGER NOT NULL, seal TEXT NOT NULL)''')
    key = (scope, 'offer:fixture:fx-zero')
    where = ' WHERE principal_scope=? AND offer_id=?'
    offer = json.loads(db.execute('SELECT payload FROM media_delivery_offers' + where, key).fetchone()[0])
    offer.update(width=width, height=height, rendition_id=f'h264-{height}p')
    offer['verified_readiness_evidence'].update(width=width, height=height,
        content_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
        destination_path_sha256=hashlib.sha256(os.fsencode(source)).hexdigest())
    db.execute('UPDATE media_delivery_offers SET payload=?' + where,
               (json.dumps(offer, sort_keys=True, separators=(',', ':')), *key))
(root / 'private/hls-preparation').touch(exist_ok=False)
