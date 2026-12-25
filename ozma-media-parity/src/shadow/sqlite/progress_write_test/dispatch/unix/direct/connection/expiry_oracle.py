"""Independent controller deadlines. Patch only module clocks in this subprocess."""
from datetime import datetime, timezone
import json
from types import SimpleNamespace
from unittest.mock import patch
from controller import jellyfin_compat, media_index, media_hls
from shadow_controller_capture import SCOPE

BASE = 2051222400
OFFER = 'offer:fixture:fx-zero'


def stamp(offset):
    return datetime.fromtimestamp(BASE + offset, timezone.utc).isoformat()


def refresh(db, offset):
    with db:
        payload = json.loads(db.execute('SELECT payload FROM media_delivery_offers WHERE offer_id=?', (OFFER,)).fetchone()[0])
        payload['observed_at'] = payload['verified_readiness_evidence']['observed_at'] = stamp(offset)
        db.execute('UPDATE media_delivery_offers SET payload=?,observed_at=? WHERE offer_id=?',
                   (json.dumps(payload, sort_keys=True, separators=(',', ':')), stamp(offset), OFFER))


def exercise(private, client, index, ref, runtime, db, item, alice, native, target):
    offset = 0

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return cls.fromtimestamp(BASE + offset, tz)

    for store in [ref, native]:
        refresh(store, 0)
        with store:
            store.execute('UPDATE media_offer_grants SET valid_from=?,valid_until=? WHERE offer_id=?',
                          (stamp(0), stamp(60), OFFER))
    (private / 'clock').write_text(str(BASE))
    (private / 'library-ids.json').write_text(json.dumps({SCOPE: {'items': {'fx-zero': item}}}))
    # Keep login auth independent of the 12-hour idle boundary.
    with target:
        target.execute('CREATE TABLE fixture_login_clock(at INTEGER NOT NULL)')
        target.execute('INSERT INTO fixture_login_clock VALUES(?)', (BASE,))
        target.execute('''CREATE TRIGGER fixture_login AFTER INSERT ON compat_tokens BEGIN
            UPDATE compat_tokens SET expires_at=(SELECT at+86400 FROM fixture_login_clock)
            WHERE token_hash=NEW.token_hash; END''')
    runtime.token_ttl_seconds = 86400
    body = dict(UserId=alice, MediaSourceId=item, EnableDirectPlay=False, EnableTranscoding=True,
                DeviceProfile={'TranscodingProfiles': [dict(Type='Video', Protocol='hls', VideoCodec='h264', AudioCodec='aac')]})
    path = f'/Items/{item}/PlaybackInfo'
    publish = index.publish_hls_session

    def published(*args, **kwargs):
        nonlocal offset
        result = publish(*args, **kwargs)
        if offset == 0:
            offset = 7
        return result

    statuses = []
    with (patch.object(jellyfin_compat, 'time', SimpleNamespace(time=lambda: BASE + offset)),
          patch.object(jellyfin_compat, 'datetime', Clock), patch.object(media_index, 'datetime', Clock),
          patch.object(index, 'publish_hls_session', published)):
        token = client.post('/Users/AuthenticateByName', json={'Username': 'one', 'Pw': 'synthetic-one'}).json()['AccessToken']
        headers = {'X-Emby-Token': token}

        def post(url, data, expected=204):
            reply = client.post(url, json=data, headers=headers)
            assert reply.status_code == expected, (offset, reply.status_code)
            return reply.json() if expected == 200 else None

        first = post(path, body, 200)
        play = first['PlaySessionId']
        event = dict(ItemId=item, PlaySessionId=play)
        master = first['MediaSources'][0]['DirectStreamUrl']
        hls = runtime.hls_session_for_playback(play)
        assert index.get_hls_session(hls, SCOPE).expires_at.timestamp() == BASE + 14400
        assert db.execute('SELECT expires_at FROM compat_stream_tickets').fetchone()[0] == BASE + 14407
        post('/Sessions/Playing', event)
        for offset in [59, 60, 61, 14399, 14400, 14406, 14407]:
            if offset == 61:
                with ref:
                    ref.execute('UPDATE media_offer_grants SET valid_until=NULL WHERE offer_id=?', (OFFER,))
            statuses.append(client.get(master).status_code)
            if offset == 60:
                post(path, body, 404)
                assert index.get_hls_session(hls, SCOPE) is not None
            if offset == 14399:
                assert media_hls.cleanup_configured_hls_packages(index, at=Clock.now(timezone.utc)) == 0
            if offset == 14400:
                assert media_hls.cleanup_configured_hls_packages(index, at=Clock.now(timezone.utc)) == 1
                assert not (private / 'vod' / hls).exists()
                assert runtime.hls_session_for_playback(play) == hls
                assert runtime.playback_session(play, alice, token)['state'] == 'playing'
        assert statuses == [200, 404, 200, 200, 404, 404, 401]
        refresh(ref, offset)
        post(path, body, 200)  # discard the response
        assert db.execute('SELECT count(*) FROM compat_stream_tickets').fetchone()[0] == 1
        offset = 28806
        refresh(ref, offset)
        post(path, body, 503)
        offset += 1
        # Capacity ignores expired rows even before scheduled cleanup.
        fresh = post(path, body, 200)
        assert media_hls.cleanup_configured_hls_packages(index, at=Clock.now(timezone.utc)) == 1
        assert client.get(fresh['MediaSources'][0]['DirectStreamUrl']).status_code == 200
        post('/Sessions/Playing/Progress', event)
        post('/Sessions/Playing/Stopped', dict(ItemId=item, PlaySessionId=fresh['PlaySessionId']))
        states = []
        for offset in [57607, 57608, 72007, 72008]:
            if offset in (57607, 72007):
                refresh(ref, offset)
            r = client.get('/Sessions', headers=headers)
            assert r.status_code == 200
            states.append([len(r.json()), *[row[0] for row in db.execute('SELECT state FROM compat_sessions ORDER BY started_at')]])
        assert states == [[1,'playing','created','stopped'], [1,'playing','stopped','stopped'],
                          [1,'playing','stopped','stopped'], [0,'stopped','stopped','stopped']]
        # Python runs the history sweep lazily, scoped to this viewer. A new
        # login sees the same retention cutoff even after the old login expires.
        retention = []
        offset = 28807 + 30 * 86400 - 1
        token = client.post('/Users/AuthenticateByName', json={'Username': 'one', 'Pw': 'synthetic-one'}).json()['AccessToken']
        for offset in [offset, offset + 1, offset + 2]:
            assert db.execute('SELECT count(*) FROM compat_sessions').fetchone()[0] == 3
            assert client.get('/Sessions', headers={'X-Emby-Token': token}).status_code == 200
            retention.append(db.execute('SELECT count(*) FROM compat_sessions').fetchone()[0])
        assert retention == [3, 3, 2]
    return [dict(path=path, data=body, statuses=statuses, states=states, retention=retention)]
