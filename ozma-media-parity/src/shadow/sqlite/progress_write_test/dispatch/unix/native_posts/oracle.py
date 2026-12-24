"""Real controller and MediaRouter; all device and search I/O is in memory."""
import json
import os
from datetime import datetime
from pathlib import Path
import sqlite3
import sys
from unittest.mock import patch

os.umask(0o077)
sys.path.insert(0, str(Path(__file__).resolve().parents[7] / 'scripts'))
from shadow_controller_capture import ControllerHarness, IdentityKeyPair, SEED, USER_ID, OTHER_USER_ID, SCOPE
from controller.auth import verify_jwt, MEDIA_CONTENT_AUDIENCE
from controller.media_router import (MediaRouter, MediaRouterConfig, MediaItem,
                                     KodiCommandOutcomeUnknown, MediaRouterError)

private = Path('private/posts').resolve()
private.mkdir()
db = sqlite3.connect(private / 'copy.db')
sqlite3.connect('index/native.sqlite').backup(db)
key = IdentityKeyPair.from_seed(SEED)
h = ControllerHarness(private, private / 'copy.db', key, 'legacy')
with patch.dict(os.environ, OZMA_MEDIA_KODI_DEVICE_ID='fake'):
    managed = ControllerHarness(private, private / 'copy.db', key, 'managed')
offer = 'offer:fixture:fx-a'
grant = 'grant:fixture:fx-a'
origin = 'http://127.0.0.1:5055'
endpoint = origin + '/api/v1/media/offers/offer%3Afixture%3Afx-a/content'
stamp, payload = db.execute('SELECT observed_at,payload FROM media_delivery_offers WHERE offer_id=? AND principal_scope=?', (offer, SCOPE)).fetchone()
at = datetime.fromisoformat(stamp)
revision = json.loads(payload)['source_revision']
authorize = h.index.authorize_delivery_offer
active = h.index.offer_grant_is_active
h.index.authorize_delivery_offer = lambda *args: authorize(*args, at=at)
h.index.offer_grant_is_active = lambda *args, **kw: active(*args, **kw, at=at) and not state.get('inactive')
calls, cases = [], []


class Device(MediaRouter):
    async def search_with_status(self, query, *, kind):
        calls.append(['search', query, kind])
        return [MediaItem(id=str(7+i), title='Demo', kind='movie', year=2020+i,
                          source='kodi', raw={'file': 'hidden-path'}) for i in range(state['hits'])], state['unavailable']

    async def _ensure_tv_on(self):
        calls.append(['tv'])

    async def _ensure_kodi_ready(self):
        calls.append(['ready'])

    async def _kodi(self, method, params=None):
        if method == 'Player.Open' and 'file' in params['item']:
            url, token = params['item']['file'].split('|Cookie=ozma_media_content%3D')
            assert url == endpoint
            claims = verify_jwt(token, key.public_key, expected_audience=MEDIA_CONTENT_AUDIENCE)
            assert claims and claims['sub'] == USER_ID and claims['principal_scope'] == SCOPE
            assert claims['scopes'] == ['read'] and claims['exp'] - claims['iat'] == 300
            assert (claims['offer_id'], claims['grant_id'], claims['source_revision']) == (offer, grant, revision)
            params = {'item': {'offer': offer, 'revision': revision}}
        calls.append([method, params])
        if method == state.get('fail'):
            raise MediaRouterError('hidden-error')
        if method == 'Player.GetActivePlayers':
            return [{'type': 'video', 'playerid': i+1} for i in range(state['players'])]
        if method == 'Player.GetItem':
            if state['granted']:
                url = endpoint if state['active_offer'] == offer else endpoint.replace('fx-a', 'fx-other')
                return {'item': {'file': url+'|Cookie=hidden-cookie'}}
            return {'item': {'type': 'movie', 'id': 7, 'label': 'Demo', 'file': 'hidden-path'}}
        if method == 'Player.GetProperties':
            if state.get('blind') and state.get('changed'):
                raise MediaRouterError('hidden-readback')
            return {'time': {'seconds': state['position']}, 'totaltime': {'hours': 2}, 'speed': state['speed']}
        if method == 'VideoLibrary.GetMovieDetails':
            return {'moviedetails': {'resume': {'position': state['resume']}}}
        if state.get('unapplied') and state.get('lost'):
            raise KodiCommandOutcomeUnknown('hidden-reply')
        if method == 'Player.Open':
            state.update(players=1, granted='offer' in params['item'], playing=params['item'])
        elif method == 'Player.Stop':
            state['players'] = 0
        elif method == 'Player.PlayPause':
            state['speed'] = int(params['play'])
        elif method == 'Player.Seek':
            t = params['value']['time']
            state['position'] = t['hours']*3600 + t['minutes']*60 + t['seconds']
        else:
            raise AssertionError(method)
        state['changed'] = True
        if state.get('lost'):
            raise KodiCommandOutcomeUnknown('hidden-reply')
        return {}


def check(route, body, status=200, *, user=USER_ID, scope='write', sql='', crash=False, **options):
    global state
    state = dict(players=int(route == 'control'), position=15, speed=1, granted=False,
                 resume=0, hits=1, unavailable=[], origin=origin, active_offer=offer)
    state.update(options)
    initial = state.copy()
    if sql:
        db.executescript(sql)
    app = managed if state.get('managed') else h
    router = Device(MediaRouterConfig(kodi_url='' if state.get('disabled') else origin,
                                      kodi_user='hidden-user', kodi_password='hidden-password',
                                      receiver_content_origin=state['origin']))
    app.app.state.media_router_runtime = None if state.get('absent') else (router, USER_ID)
    app.app.state.media_catalog_runtime = None if state.get('no_catalog') else (
        h.index, None, SCOPE, OTHER_USER_ID if state.get('foreign') else USER_ID)
    path = '/api/v1/media/' + route
    calls.clear()
    response = app.client.post(path, json=body, headers=app.auth(user_id=user, scopes=(scope,))['headers'])
    assert response.status_code == status, (route, status, response.status_code, response.text[:150])
    if status in (403, 404, 422, 503) or state.get('managed'):
        assert not calls
    cases.append(dict(path=path, body=body, status=status, user=user, scope=scope, initial=initial,
                      sql=sql, crash=crash, response=response.json(), calls=calls.copy(), after=state))


play = 'offers/offer%3Afixture%3Afx-a/play'
pause = {'action': 'pause'}
bound = dict(pause, offer_id=offer)
routes = [('control', pause), ('play', {'query': ' Demo '}), (play, {})]
for route, body in routes:
    check(route, body)
for route, body in routes:
    check(route, body, 403, user=OTHER_USER_ID)
    check(route, body, 409, managed=True)
    check(route, body, 503, absent=True)
    check(route, body, 503, disabled=True)
    check(route, dict(body, ticket='hidden-ticket'), 422)
    check(route, dict(body, target='x'*129), 422)
    check(route, body, 502, fail='Player.GetActivePlayers' if route == 'control' else 'Player.Open')
    check(route, dict(body, target='office'), 409 if route == 'control' else 200)
for body in [{}, {'action': 'seek', 'position_seconds': True}, {'action': 'seek', 'position_seconds': -1},
             dict(pause, position_seconds=2), dict(pause, offer_id='')]:
    check('control', body, 422)
for body in [{}, {'query': 'a', 'mode': 'bad'}, {'query': 'a', 'kind': 'bad'}]:
    check('play', body, 422)
for count in [0, 2]:
    check('control', pause, 409, players=count)
check('control', pause, speed=0)
check('control', pause, lost=True)
check('control', pause, 504, lost=True, blind=True)
check('control', pause, 504, lost=True, unapplied=True)
check('control', {'action': 'stop'}, 504, lost=True, unapplied=True)
check('control', {'action': 'resume'}, speed=0)
check('control', {'action': 'stop'}, lost=True)
check('control', {'action': 'seek', 'position_seconds': 3723}, lost=True)
check('control', {'action': 'seek', 'position_seconds': 7201}, 502)
check('control', bound, 502)
check('control', bound, 502, granted=True, active_offer='offer:fixture:fx-other')
check('control', bound, granted=True)
check('play', {'query': 'Demo', 'kind': 'movie', 'target': 'tv'}, resume=25, lost=True, unavailable=['jellyfin'])
check('play', {'query': 'Demo'}, hits=2)
check('play', {'query': 'Missing'}, hits=0)
check('play', {'query': 'Missing'}, hits=0, unavailable=['jellyfin'])
check(play, {}, 504, lost=True)
check(play, {}, 404, inactive=True)
for route, body in [(play, {}), ('control', bound)]:
    check(route, body, 503, origin='http://hidden-user@127.0.0.1:5055')
    check(route, body, 503, no_catalog=True)
    check(route, body, 403, foreign=True)
for suffix in ['missing', 'expired', 'revoked', 'nogrant', 'stale']:
    check(play.replace('fx-a', 'fx-'+suffix), {}, 404)
    check('control', dict(pause, offer_id='offer:fixture:fx-'+suffix), 404)
for route, body in routes:
    check(route, body, crash=True)
    check(route, body, scope='admin')
check(play, {}, 404, sql=f"UPDATE media_offer_grants SET revoked_at=valid_from WHERE principal_scope='{SCOPE}' AND grant_id='{grant}'")
check('control', bound, 404, granted=True)
print(json.dumps(cases))
