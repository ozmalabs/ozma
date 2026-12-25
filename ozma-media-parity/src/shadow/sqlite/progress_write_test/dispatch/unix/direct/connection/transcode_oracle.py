"""Python PlaybackInfo, actual local HLS packaging, delivery and stop."""
import json
import os
import re
import sqlite3
import subprocess
from controller.media_index import MediaIndex
from shadow_controller_capture import SCOPE


def check_master(master, segment):
    """Read the actual SPS and audio profile independently of the worker."""
    probe = subprocess.check_output([
        'ffprobe', '-v', 'error', '-protocol_whitelist', 'pipe', '-f', 'mpegts',
        '-show_data', '-show_entries',
        'stream=codec_name,profile,level,width,height,extradata,pix_fmt,channels,sample_rate',
        '-of', 'json', 'pipe:0'], input=segment, timeout=10)
    video, audio = json.loads(probe)['streams']
    assert (video['codec_name'], video['profile'], video['level'], video['pix_fmt']) == ('h264', 'High', 13, 'yuv420p')
    assert (video['width'], video['height']) == (320, 240)
    assert (audio['codec_name'], audio['profile'], audio['channels'], audio['sample_rate']) == ('aac', 'LC', 2, '48000')
    extra = bytes.fromhex(''.join(line[10:49] for line in video['extradata'].splitlines() if line))
    sps = re.search(rb'\x00\x00\x01\x67(.{3})', extra, re.DOTALL)
    assert sps and sps[1].hex() == '64000d'
    bandwidth = (400000 + 64000) * 110 // 100
    assert master == ('#EXTM3U\n#EXT-X-VERSION:6\n'
                      f'#EXT-X-STREAM-INF:BANDWIDTH={bandwidth},RESOLUTION={video["width"]}x{video["height"]},'
                      f'CODECS="avc1.{sps[1].hex()},mp4a.40.2"\n240p/index.m3u8\n\n')


def capture(root, private, accounts, open_client, db, expiry=False, dual=False):
    alice, bob = accounts
    src = root / 'compat/source/prepare.mp4'
    packages = private / 'vod'
    packages.mkdir()
    # Compare the same CPU profile on developer machines and GPU-less CI runners.
    os.environ.pop('OZMA_MEDIA_HLS_GPU_INDEX', None)
    os.environ.update(OZMA_MEDIA_HLS_VIDEO_ENCODER='libx264',
                      OZMA_MEDIA_HLS_ROOT=str(packages),
                      OZMA_MEDIA_SOURCE_ROOTS=json.dumps([str(src.parent)]))
    (private / 'library-scope').write_text(SCOPE)
    (private / 'logins').touch()
    (private / 'transcode').touch()
    ref = sqlite3.connect(private / 'native.sqlite')
    sqlite3.connect(root / 'index/native.sqlite').backup(ref)
    # Only the worker needs the unrelated health-check package. Python's
    # compatibility path reserves a single slot per viewer.
    with ref:
        ref.execute('DELETE FROM media_hls_sessions WHERE session_id=?', ('a'*32,))
    index = MediaIndex(private / 'native.sqlite')

    class Local:
        async def resolve_local_item_path(self, *, item_id, allowed_roots):
            assert item_id == 'fx-zero' and src.parent in allowed_roots
            return src

    client = open_client()
    client.app.state.media_catalog_runtime = (index, Local(), SCOPE, alice)
    runtime = client.app.state.jellyfin_compat_runtime
    item = runtime.compat_item_id(alice, SCOPE, 'jellyfin', 'fx-zero')
    # Only disposable worker databases have the cross-store recovery records.
    # Capture both generated identities inside FixtureWriter's issuance commit.
    with sqlite3.connect(root / 'index/native.sqlite') as native:
        native.execute('''CREATE TABLE fixture_transcode_owner(
            slot INTEGER PRIMARY KEY CHECK(slot=1), hls TEXT UNIQUE NOT NULL,
            generation INTEGER NOT NULL, seal TEXT NOT NULL, grant_id TEXT NOT NULL,
            expires_at TEXT NOT NULL)''')
    with sqlite3.connect(root / 'compat/compat.sqlite') as target:
        db.backup(target)
        target.executescript('''
            CREATE INDEX fixture_history ON compat_sessions(user_id,state,stopped_at);
            CREATE INDEX fixture_ticket_expiry ON compat_stream_tickets(user_id,expires_at);
            CREATE TABLE fixture_transcode_link(
                slot INTEGER PRIMARY KEY CHECK(slot=1), hls TEXT UNIQUE NOT NULL,
                viewer TEXT NOT NULL, item TEXT NOT NULL, offer TEXT NOT NULL, grant_id TEXT NOT NULL,
                login TEXT NOT NULL, ticket TEXT, play TEXT, phase TEXT NOT NULL, issued_at INTEGER);
            CREATE TRIGGER fixture_ticket AFTER INSERT ON compat_stream_tickets BEGIN
                DELETE FROM compat_stream_tickets WHERE ticket_hash!=NEW.ticket_hash AND expires_at<=
                    (SELECT issued_at FROM fixture_transcode_link WHERE phase='pending');
                UPDATE fixture_transcode_link SET ticket=NEW.ticket_hash
                WHERE phase='pending' AND ticket IS NULL AND viewer=NEW.user_id AND login=NEW.token_hash
                  AND item=NEW.item_id AND offer=NEW.offer_id AND grant_id=NEW.grant_id;
                UPDATE compat_stream_tickets SET expires_at=(SELECT issued_at+14400 FROM fixture_transcode_link)
                WHERE ticket_hash=NEW.ticket_hash AND EXISTS(SELECT 1 FROM fixture_transcode_link
                    WHERE ticket=NEW.ticket_hash AND issued_at IS NOT NULL);
            END;
            CREATE TRIGGER fixture_play AFTER INSERT ON compat_sessions BEGIN
                DELETE FROM compat_sessions WHERE user_id=NEW.user_id AND state='stopped' AND stopped_at<
                    (SELECT issued_at-2592000 FROM fixture_transcode_link WHERE phase='pending');
                UPDATE compat_sessions SET state='stopped',updated_at=(SELECT issued_at FROM fixture_transcode_link),
                    stopped_at=(SELECT issued_at FROM fixture_transcode_link) WHERE user_id=NEW.user_id
                    AND state!='stopped' AND session_id!=NEW.session_id AND updated_at<
                    (SELECT issued_at-43200 FROM fixture_transcode_link WHERE phase='pending');
                UPDATE fixture_transcode_link SET play=NEW.session_id, phase='issued'
                WHERE phase='pending' AND ticket IS NOT NULL AND viewer=NEW.user_id AND login=NEW.token_hash
                  AND item=NEW.item_id AND offer=NEW.offer_id AND grant_id=NEW.grant_id;
                UPDATE compat_sessions SET started_at=(SELECT issued_at FROM fixture_transcode_link),
                    updated_at=(SELECT issued_at FROM fixture_transcode_link)
                WHERE session_id=NEW.session_id AND EXISTS(SELECT 1 FROM fixture_transcode_link
                    WHERE play=NEW.session_id AND issued_at IS NOT NULL);
            END;
        ''')
    if expiry:
        from expiry_oracle import exercise
        return exercise(private, client, index, ref, runtime, db, item, alice, native, target)
    token = client.post('/Users/AuthenticateByName', json={'Username': 'one', 'Pw': 'synthetic-one'}).json()['AccessToken']
    headers = {'X-Emby-Token': token}
    second = client.post('/Users/AuthenticateByName', json={'Username': 'one', 'Pw': 'synthetic-one'}).json()['AccessToken']
    body = dict(UserId=alice, MediaSourceId=item, EnableDirectPlay=False, EnableTranscoding=True,
                DeviceProfile={'TranscodingProfiles': [dict(Type='Video', Protocol='hls', VideoCodec='h264', AudioCodec='aac')]})
    if dual:
        from ladder_oracle import exercise
        return exercise(client, runtime, index, ref, packages, item, body, headers)
    cases = []
    for prefix in ['', '/emby']:
        path = f'{prefix}/Items/{item}/PlaybackInfo'
        for data, status in [(dict(body, UserId=bob), 404), (dict(body, MediaSourceId='missing'), 404),
                             (dict(body, EnableTranscoding=False), 200), (dict(body, DeviceProfile={}), 200), (body, 200)]:
            r = client.post(path, json=data, headers=headers)
            assert r.status_code == status, (path, r.status_code, r.json().get('detail'))
            doc = r.json()
            play = doc.pop('PlaySessionId', None)
            if play:
                assert len(play) == 36
            case = dict(path=path, data=data, status=status, doc=doc)
            cases.append(case)
            if data != body:
                assert not list(packages.iterdir())
                continue
            source, = doc['MediaSources']
            busy = client.post(path, json=data, headers=headers)
            assert busy.status_code == 503 and busy.json() == {'detail': 'HLS transcoding could not be prepared'}
            master = source.pop('DirectStreamUrl')
            assert source.pop('Path') == source.pop('StreamUrl') == 'http://testserver'+master
            hls = runtime.hls_session_for_playback(play)
            assert master.startswith(f'/Videos/{item}/hls/{play}/{hls}/master.m3u8?PlaySessionId={play}&api_key=')
            ticket = master.split('api_key=')[1]
            assert runtime.authorize_stream_ticket(ticket, item)['user_id'] == alice
            assert index.get_hls_session(hls, SCOPE).package_root == packages / hls
            target = master
            playlists = []
            for parent, name in [('master.m3u8', '240p/index.m3u8'), ('240p/index.m3u8', '240p/segment_00000.ts')]:
                r = client.get(prefix+target)
                assert r.status_code == 200 and r.headers['cache-control'] == 'private, no-store'
                target, = [line for line in r.text.splitlines() if line and not line.startswith('#')]
                assert target == f'/Videos/{item}/hls/{play}/{hls}/{name}?api_key={ticket}&PlaySessionId={play}'
                raw = (packages / hls / parent).read_bytes()
                child = name.removeprefix('240p/') if parent.startswith('240p/') else name
                assert raw.count(child.encode()) == 1 and r.content == raw.replace(child.encode(), target.encode())
                playlists.append(raw.decode('ascii'))
            case['playlists'] = playlists
            r = client.get(prefix+target)
            assert r.status_code == 200 and r.content == (packages / hls / '240p/segment_00000.ts').read_bytes()
            check_master(playlists[0], r.content)
            subprocess.run(['ffmpeg', '-v', 'error', '-xerror', '-protocol_whitelist', 'pipe', '-f', 'mpegts',
                            '-i', 'pipe:0', '-map', '0:v:0', '-map', '0:a:0', '-f', 'null', '-'],
                           input=r.content, timeout=15, check=True)
            event = dict(ItemId=item, PlaySessionId=play)
            assert client.post(prefix+'/Sessions/Playing/Stopped', json=event,
                               headers={'X-Emby-Token': second}).status_code == 404
            with ref:
                ref.execute("UPDATE media_offer_grants SET revoked_at=valid_from WHERE principal_scope=? AND grant_id='grant:fixture:fx-zero'", (SCOPE,))
            assert client.get(master).status_code == 404
            assert client.get(target).status_code == 404
            stop = client.post(prefix+'/Sessions/Playing/Stopped', json=event, headers=headers)
            assert stop.status_code == 204 and stop.headers['x-ozma-progress-mode'] == 'provider-read-only'
            assert runtime.hls_session_for_playback(play) is None and not (packages / hls).exists()
            assert runtime.authorize_stream_ticket(ticket, item) is not None
            assert index.get_hls_session(hls, SCOPE) is None and client.get(target).status_code == 404
            with ref:
                ref.execute("UPDATE media_offer_grants SET revoked_at=NULL WHERE principal_scope=? AND grant_id='grant:fixture:fx-zero'", (SCOPE,))
    return cases
