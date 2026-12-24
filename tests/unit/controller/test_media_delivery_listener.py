"""Disposable loopback transport for the existing content route and cookie."""

from contextlib import contextmanager
from dataclasses import replace
import fcntl
import re
import socket
from threading import Thread
from types import SimpleNamespace

import httpx
import pytest
from fastapi.testclient import TestClient
from starlette.responses import Response
import uvicorn

from controller import api, auth
from controller.media_catalog_runtime import configured_runtime
from controller.scenarios import ScenarioManager
from controller.state import AppState
from controller.transport import IdentityKeyPair
from .test_content_ticket_binding import (
    AUDIENCE, SCOPE, USER_ID, _binding, _build_env, _sign_claims,
)

pytestmark = pytest.mark.unit
COOKIE = 'ozma_media_content'
CONTROL = 'http://127.0.0.1:7380'  # TestClient only; no socket at this address.


def _delivery_app(tmp_path, public_key):
    state = AppState()
    # build_app captures .public_key at construction. No private key on this app.
    app = api.build_app(
        state, ScenarioManager(tmp_path / 'delivery.json', state),
        auth_config=auth.AuthConfig(enabled=True),
        jwt_keypair=SimpleNamespace(public_key=public_key),
    )
    app.state.media_catalog_runtime = configured_runtime()
    assert app.state.media_catalog_runtime[1] is None

    @app.middleware('http')
    async def content_only(request, call_next):
        if request.method not in {'GET', 'HEAD'} or not re.fullmatch(
            r'/api/v1/media/offers/[^/]+/content', request.scope['path'],
        ):
            return Response(status_code=404)
        if 'authorization' in request.headers:
            return Response(status_code=401)
        return await call_next(request)

    return app


@contextmanager
def _loopback(app):
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        sock.listen()
        server = uvicorn.Server(uvicorn.Config(
            app, lifespan='off', ws='none', proxy_headers=False, access_log=False,
            log_config=None, timeout_graceful_shutdown=2,
        ))
        thread = Thread(target=server.run, kwargs={'sockets': [sock]}, daemon=True)
        origin = f'http://127.0.0.1:{sock.getsockname()[1]}'
        thread.start()
        try:
            with httpx.Client(base_url=origin, trust_env=False, timeout=5) as client:
                yield client
        finally:
            server.should_exit = True
            thread.join(timeout=5)
            assert not thread.is_alive()


@pytest.fixture
def delivery(tmp_path, monkeypatch):
    env = _build_env(tmp_path, monkeypatch)
    original = api._create_media_content_ticket

    def sign(controller_key, *, subject, claims):
        assert controller_key is env.keypair
        return original(env.media_key, subject=subject, claims=claims)

    monkeypatch.setattr(api, '_create_media_content_ticket', sign)
    # Replace the verifier between completed requests, keeping the TCP origin.
    target = SimpleNamespace()

    def rotate():
        env.media_key = IdentityKeyPair.generate()
        assert env.media_key.public_key != env.keypair.public_key
        target.app = _delivery_app(tmp_path, env.media_key.public_key)

    async def listener(scope, receive, send):
        await target.app(scope, receive, send)

    rotate()
    env.rotate = rotate
    env.bearer = 'Bearer ' + auth.create_jwt(env.keypair, ['read'], subject=USER_ID)
    env.issue_path = env.first.url + '-ticket'
    with TestClient(env.app, base_url=CONTROL) as env.control, _loopback(listener) as env.http:
        assert env.http.base_url.port != httpx.URL(CONTROL).port
        yield env


def _issue(env):
    response = env.control.post(env.issue_path, headers={'Authorization': env.bearer})
    assert response.status_code == 200
    assert response.json() == {'content_url': env.first.url, 'expires_in': 300}
    assert response.headers['cache-control'] == 'no-store'
    ticket = response.cookies[COOKIE]
    claims = auth.verify_jwt(ticket, env.media_key.public_key, expected_audience=AUDIENCE)
    assert claims['sub'] == USER_ID and claims['scopes'] == ['read']
    assert claims['exp'] - claims['iat'] == 300
    for field, expected in _binding(env.first).items():
        assert claims[field] == expected
    assert auth.verify_jwt(ticket, env.keypair.public_key, expected_audience=AUDIENCE) is None
    env.http.cookies.update(response.cookies)
    return ticket


def test_listener_bytes_and_validators(delivery):
    env = delivery
    _issue(env)
    url, data = env.first.url, env.first.content
    etag = f'"{env.first.offer.source_revision}"'
    full = env.http.get(url)
    assert full.status_code == 200 and full.content == data
    head = env.http.head(url, headers={'Range': 'bytes=2-5'})
    assert head.status_code == 200 and head.content == b''
    for response in (full, head):
        assert response.headers['etag'] == etag
        assert response.headers['accept-ranges'] == 'bytes'
        assert response.headers['cache-control'] == 'private, no-store'
        assert response.headers['content-length'] == str(len(data))
        assert 'content-range' not in response.headers

    for value, start, end in (
        ('2-5', 2, 5), ('6-', 6, len(data) - 1), ('-4', len(data) - 4, len(data) - 1),
    ):
        part = env.http.get(url, headers={'Range': 'bytes=' + value, 'If-Range': etag})
        assert part.status_code == 206 and part.content == data[start:end + 1]
        assert part.headers['content-range'] == f'bytes {start}-{end}/{len(data)}'
        assert part.headers['content-length'] == str(end - start + 1)
        assert part.headers['etag'] == etag
    for value in (f'{len(data)}-', '4-2', '0-1,3-4'):
        bad = env.http.get(url, headers={'Range': 'bytes=' + value})
        assert bad.status_code == 416
        assert bad.headers['content-range'] == f'bytes */{len(data)}'
    for headers in (
        {'Range': 'bytes=2-5', 'If-Range': '"stale"'},
        {'Range': 'bytes=2-5', 'If-Range': 'W/' + etag},
        {'If-None-Match': '"stale"', 'If-Match': '*'},
    ):
        result = env.http.get(url, headers=headers)
        assert result.status_code == 200 and result.content == data


def test_listener_preconditions_before_range(delivery):
    env = delivery
    _issue(env)
    url = env.first.url
    etag = f'"{env.first.offer.source_revision}"'
    for method in ('GET', 'HEAD'):
        for conditions, status in (
            ({'If-Match': '"stale"'}, 412),
            ({'If-Match': 'W/' + etag, 'If-None-Match': '*'}, 412),
            ({'If-None-Match': etag}, 304),
            ({'If-Match': etag, 'If-None-Match': '*'}, 304),
            ({'If-None-Match': f'"old,tag", W/{etag}'}, 304),
        ):
            result = env.http.request(method, url, headers={
                **conditions, 'Range': 'bytes=4-2', 'If-Range': etag,
            })
            assert result.status_code == status and result.content == b''
            assert result.headers['etag'] == etag
            assert result.headers['cache-control'] == 'private, no-store'
            assert 'content-range' not in result.headers
            assert result.headers.get('content-length') == ('0' if status == 412 else None)
            with (env.root / env.first.filename).open('rb') as file:
                fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)

    part = env.http.get(url, headers=[
        ('If-Match', '"old,tag"'), ('If-Match', etag), ('If-None-Match', '"other"'),
        ('Range', 'bytes=2-5'), ('If-Range', etag),
    ])
    assert part.status_code == 206 and part.content == env.first.content[2:6]


def test_listener_denials_precede_preconditions(delivery):
    env = delivery
    path = env.root / env.first.filename

    def denied(status):
        for headers in ({'If-None-Match': '*'}, {'If-Match': '"stale"'}):
            result = env.http.get(env.first.url, headers=headers)
            assert result.status_code == status and 'etag' not in result.headers

    denied(401)
    _issue(env)
    path.write_bytes(b'x' * len(env.first.content))
    denied(404)
    path.write_bytes(env.first.content)
    assert env.index.revoke_offer_grant(SCOPE, env.first.grant.grant_id)
    denied(404)


def test_listener_credentials_and_cookie_scope(delivery):
    env = delivery
    url = env.first.url
    assert env.control.post(env.issue_path).status_code == 401
    assert env.http.get(url).status_code == 401
    assert env.http.post(env.issue_path).status_code == 404
    assert env.http.get('/api/v1/media/offers/select').status_code == 404
    ticket = _issue(env)
    cookie = next(iter(env.http.cookies.jar))
    assert not cookie.domain_specified and cookie.path == url
    assert env.http.get(url).status_code == 200
    assert env.control.get(url).status_code == 401
    assert env.control.post(env.issue_path, headers={'Authorization': 'Bearer ' + ticket}).status_code == 401
    for path in (env.second.url, env.issue_path, 'http://localhost:7380' + url):
        assert 'cookie' not in env.http.build_request('GET', path).headers
    env.http.cookies.clear()
    for bearer in (env.bearer, 'Bearer ' + ticket):
        assert env.http.get(url, headers={'Authorization': bearer}).status_code == 401
    wrong_key = _sign_claims(env.keypair, extra=_binding(env.first))
    for token in (wrong_key, env.bearer.split()[1]):
        assert env.http.get(url, headers={'Cookie': f'{COOKIE}={token}'}).status_code == 401
    assert env.http.get(env.second.url, headers={'Cookie': f'{COOKIE}={ticket}'}).status_code == 401
    for subject, change, status in (
        ('bob', {}, 403), (USER_ID, {'principal_scope': 'viewer:bob'}, 404),
        (USER_ID, {'source_revision': '0' * 64}, 404),
        (USER_ID, {'grant_id': 'grant:other'}, 404),
    ):
        token = _sign_claims(env.media_key, subject=subject, extra=_binding(env.first) | change)
        assert env.http.get(url, headers={'Cookie': f'{COOKIE}={token}'}).status_code == status


def test_listener_reauthorizes_subsequent_requests(delivery, monkeypatch):
    env = delivery
    url = env.first.url
    headers = {'Range': 'bytes=3-8'}
    ticket = _issue(env)
    assert env.http.get(url, headers=headers).status_code == 206
    claims = auth.verify_jwt(ticket, env.media_key.public_key, expected_audience=AUDIENCE)
    with monkeypatch.context() as clock:
        clock.setitem(api.verify_jwt.__globals__, 'time', SimpleNamespace(time=lambda: claims['exp'] + 1))
        expired = env.http.get(url, headers=headers)
        assert 'cookie' in expired.request.headers
        assert expired.status_code == 401
    assert env.http.head(url).status_code == 200
    env.rotate()
    assert env.http.get(url, headers=headers).status_code == 401
    _issue(env)
    assert env.http.get(url, headers=headers).status_code == 206
    assert env.index.revoke_offer_grant(SCOPE, env.first.grant.grant_id)
    assert env.http.get(url, headers=headers).status_code == 404
    assert env.http.head(url).status_code == 404
    env.first.grant = replace(env.first.grant, grant_id='grant:replacement')
    env.index.put_offer_grant(env.first.grant)
    assert env.http.get(url, headers=headers).status_code == 404
    _issue(env)
    renewed = env.http.get(url, headers=headers)
    assert renewed.status_code == 206 and renewed.content == env.first.content[3:9]
