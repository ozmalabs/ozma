#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Bounded same-host Python owner crash/reopen drill. Does not qualify Rust writers."""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
import json
from pathlib import Path
import signal
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time

import httpx

if __package__:
    from . import qualify_media_rollback as base
else:
    import qualify_media_rollback as base


class RehearsalError(RuntimeError):
    """Only fixed, credential-free diagnostic messages belong here."""


def check(condition, message):
    if not condition:
        raise RehearsalError(message)


def body(response):
    check(response.status_code == 200, f"Unexpected HTTP {response.status_code}")
    return response.json()


@contextmanager
def owner(command, env, origin):
    process = subprocess.Popen(command, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        with httpx.Client(base_url=origin, trust_env=False, timeout=3) as client:
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                check(process.poll() is None, "Packaged owner exited during startup")
                try:
                    if client.get('/health').status_code == 200:
                        break
                except httpx.ConnectError:
                    pass
                time.sleep(.05)
            else:
                raise RehearsalError("Owner startup timed out")
            yield process, client
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)


def instrument(index):
    # Log every committed upsert, including repeats that leave the same final value.
    with closing(sqlite3.connect(index.as_uri() + '?mode=rw', uri=True)) as db:
        db.execute('CREATE TABLE rehearsal_writes(position_ms INTEGER NOT NULL)')
        for action in ('INSERT', 'UPDATE'):
            db.execute(f'''CREATE TRIGGER record_{action} AFTER {action} ON media_playback_progress
                           BEGIN INSERT INTO rehearsal_writes VALUES (NEW.position_ms); END''')


def reconcile(acknowledged, attempted, committed):
    check(len(acknowledged) >= 3 and len(set(attempted)) == len(attempted), 'Invalid load history')
    check(attempted[:len(acknowledged)] == acknowledged and len(attempted) - len(acknowledged) <= 1,
          'Unexpected unacknowledged operations')
    check(committed == acknowledged or committed == attempted, 'Lost, reordered or replayed progress')


def inspect(stores, lease):
    index, playback, compat = stores
    for path in stores:
        with closing(sqlite3.connect(path.as_uri() + '?mode=ro', uri=True)) as db:
            check(db.execute('PRAGMA integrity_check').fetchall() == [('ok',)], 'SQLite integrity failure')
            check(not db.execute('PRAGMA foreign_key_check').fetchall(), 'Broken foreign key')
            if path == index:
                writes = [r[0] for r in db.execute('SELECT position_ms FROM rehearsal_writes ORDER BY rowid')]
                check(writes and db.execute('SELECT position_ms FROM media_playback_progress').fetchall()
                      == [(writes[-1],)], 'Unexpected progress state')
            elif path == playback:
                rows = db.execute('SELECT session_id,generation FROM playback_owner_sessions').fetchall()
                check(rows == [(lease['session_id'], lease['generation'])], 'Playback lease drift')
            elif path == compat:
                check(db.execute('SELECT count(*) FROM compat_tokens').fetchone() == (1,), 'Token count drift')
    return writes


class InjectedResponseLoss(httpx.ReadError):
    """Only raised after verifying a real successful progress response."""


def loaded_kill(process, client, token, offer, command, env, response_loss=False):
    stop = threading.Event()
    kill_started = threading.Event()
    drop_next = threading.Event()
    loss_observed = threading.Event()
    reads, attempted, acknowledged = [], [], []

    def lose_response(response):
        request = response.request
        if drop_next.is_set() and request.method == 'POST' and request.url.path == base._progress_url():
            drop_next.clear()
            try:
                response.read()
                check(body(response)['progress']['position_ms'] == attempted[-1],
                      'Wrong server acknowledgement before response loss')
            finally:
                response.close()
            raise InjectedResponseLoss('Injected lost progress response', request=request)

    if response_loss:
        client.event_hooks['response'].append(lose_response)

    def worker(write):
        for i in range(1000):
            if stop.is_set():
                return
            try:
                if write:
                    position = 500 + i
                    attempted.append(position)
                    result = body(base._save_progress(client, token, offer, position, 3000))
                    check(result['progress']['position_ms'] == position, 'Wrong write acknowledgement')
                    acknowledged.append(position)
                else:
                    result = body(base._request(client, 'GET', '/api/v1/media/catalog/browse', token=token))
                    check(len(result['items']) == 1, 'Unexpected catalog')
                    reads.append(i)
            except InjectedResponseLoss:
                check(write and response_loss, 'Unexpected response loss injection')
                loss_observed.set()
                return
            except httpx.TransportError:
                if kill_started.is_set():
                    return
                raise
            if stop.wait(.01):
                return
        raise RehearsalError('Load request budget exhausted')

    with ThreadPoolExecutor(max_workers=2) as pool:
        workers = [pool.submit(worker, write) for write in (True, False)]

        def wait_for(count):
            deadline = time.monotonic() + 5
            while min(len(reads), len(acknowledged)) < count:
                for future in workers:
                    if future.done():
                        future.result()
                check(time.monotonic() < deadline, 'Load stalled')
                time.sleep(.005)

        try:
            wait_for(3)
            for _ in range(3):
                before = len(reads), len(acknowledged)
                refusal = subprocess.run(command, env=env, capture_output=True, timeout=6)
                check(refusal.returncode > 0 and b'single-owner lock is held' in refusal.stdout + refusal.stderr,
                      'Contender did not fail on the owner lock')
                for future in workers:
                    if future.done():
                        future.result()
                if len(reads) > before[0] and len(acknowledged) > before[1]:
                    break
            else:
                raise RehearsalError('Insufficient load during contention')
            if response_loss:
                drop_next.set()
                workers[0].result(timeout=5)
                check(loss_observed.is_set(), 'Writer did not observe response loss')
            check(process.poll() is None, 'Owner died before injection')
            kill_started.set()
            process.kill()
        finally:
            stop.set()
        check(process.wait(timeout=5) == -signal.SIGKILL, 'Expected SIGKILL')
        for future in workers:
            future.result()
    return len(reads), attempted, acknowledged


def run_rehearsal(*, response_loss=False):
    with tempfile.TemporaryDirectory(prefix='ozma-loaded-', dir='/tmp') as directory:
        private = base.validate_isolated_directory(directory)
        root = private / 'service'
        port = base._free_loopback_port()
        origin = f'http://127.0.0.1:{port}'
        base._run_service(['setup', '--host', '127.0.0.1', '--port', str(port),
                           '--shared-playback', '--jellyfin-compat'], root=root, timeout=20)
        settings = base._read_private_env(root / 'media.env')
        check(settings['OZMA_API_HOST'] == '127.0.0.1' and int(settings['OZMA_API_PORT']) == port
              and not any(k.startswith('OZMA_JELLYFIN_') and not k.startswith('OZMA_JELLYFIN_COMPAT')
                          for k in settings), 'Unsafe service configuration')
        stores = [Path(settings[key]).resolve() for key in
                  ('OZMA_MEDIA_INDEX_PATH', 'OZMA_MEDIA_PLAYBACK_DB', 'OZMA_JELLYFIN_COMPAT_DB')]
        check(all(path.is_relative_to(root) for path in stores), 'Store escaped private root')
        base._generate_clip(root / 'media' / base.CLIP_NAME)
        base._run_service(['scan'], root=root, timeout=20)
        instrument(stores[0])
        username = settings['OZMA_MEDIA_SERVICE_LOGIN_USERNAME']
        password = settings['OZMA_MEDIA_SERVICE_LOGIN_PASSWORD']
        command = [sys.executable, str(base.SERVICE_SCRIPT), 'run', '--root', str(root)]
        env = dict(base._isolated_env(), HOME=directory, TMPDIR=directory)
        with owner(command, env, origin) as (process, client):
            token, user = base._login(client, username, password)
            compat = body(client.post('/Users/AuthenticateByName', json={'Username': username, 'Pw': password}))
            catalog = body(base._request(client, 'GET', '/api/v1/media/catalog/browse', token=token))
            identity = catalog['items'][0]['media_identity']
            work, edition = identity['work_id'], identity['edition_id']
            offer = body(base._select_offer(client, token, work, edition))['offer']['offer_id']
            lease = body(base._request(client, 'POST', '/api/v1/media/playback/open', token=token,
                         json_body={'offer_id': offer, 'owner_id': 'loaded', 'encoder_id': 'libx264',
                                    'destination_id': 'local'}))
            reads, attempted, acknowledged = loaded_kill(process, client, token, offer, command, env, response_loss)

        history = inspect(stores, lease)
        reconcile(acknowledged, attempted, history)
        with owner(command, env, origin) as (successor, client):
            token, recovered_user = base._login(client, username, password)
            check(user == recovered_user, 'Owner identity changed')
            me = body(client.get('/Users/Me', headers={'X-Emby-Token': compat['AccessToken']}))
            check(me['Id'] == compat['User']['Id'], 'Compatibility identity changed')
            playback = body(base._request(client, 'GET', '/api/v1/media/playback', token=token,
                                           params={'session_id': lease['session_id']}))
            check(playback['generation'] == lease['generation'] and playback['session_id'] == lease['session_id'],
                  'Playback not recovered')
            observed = body(base._get_progress(client, token, work, edition))['progress']
            check(observed['position_ms'] == history[-1], 'Recovered progress mismatch')
            if response_loss:
                check(len(attempted) == len(acknowledged) + 1 and observed['position_ms'] == attempted[-1]
                      and history == attempted, 'Successor GET did not resolve the lost response')
            check(inspect(stores, lease) == history, 'History changed during reopen')
            saved = body(base._save_progress(client, token, offer, 1800, 3000))
            check(saved['progress']['position_ms'] == 1800, 'Successor write failed')
            base._run_service(['health'], root=root, timeout=15)
            check(successor.poll() is None, 'Successor exited')
        check(inspect(stores, lease) == history + [1800], 'Unexpected successor mutation history')
    return {'ok': True, 'scope': 'python-only-same-host', 'rust_writer_qualified': False,
            'reads': reads, 'acknowledged': len(acknowledged), 'attempted': len(attempted),
            'committed_before_reopen': len(history), 'contender_refused': True,
            'responses_dropped': int(response_loss), 'successor_get_position_ms': observed['position_ms'],
            'lost_response_resolved_by_get': len(history) > len(acknowledged),
            'replay_detected': False, 'healthy_successor': True, 'sqlite_integrity': True}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--response-loss', action='store_true',
                        help='Hide one successful progress response from the writer before SIGKILL')
    args = parser.parse_args()
    try:
        print(json.dumps(run_rehearsal(response_loss=args.response_loss), sort_keys=True))
    except Exception as exc:
        reason = str(exc) if isinstance(exc, RehearsalError) else type(exc).__name__
        print(json.dumps({'ok': False, 'error': reason}), file=sys.stderr)
        sys.exit(1)
