#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Kill the disposable Linux Rust owner before and after commit in separate handoffs."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
import hashlib
import json
from pathlib import Path
import secrets
import select
import shutil
import signal
import sqlite3
import subprocess
import sys
import threading


DEFAULT_HELPER = (Path(__file__).resolve().parents[1] /
                  'ozma-media-parity/target/debug/cross_owner_fixture')
COMMITTED_AT = '2030-01-02T03:04:05+00:00'


class RehearsalError(RuntimeError):
    """Fixed diagnostics only; never include credentials or child output."""


def check(ok, message):
    if not ok:
        raise RehearsalError(message)


@contextmanager
def disposable():
    nonce = secrets.token_hex(16)
    root = Path('/tmp') / f'ozma-cross-owner-{nonce}'
    root.mkdir(mode=0o700)
    try:
        yield root, nonce
    finally:
        shutil.rmtree(root)


def progress(item, *, committed=False, timestamp=None):
    edition = f'ozma-local:{item}'
    return dict(principal_scope='local/media', work_id=f'asset:{edition}', edition_id=edition,
                position_ms=1750 if committed else 500, duration_ms=3000, watched=False,
                updated_at=COMMITTED_AT if committed else timestamp)


def exact(actual, expected):
    check(json.dumps(actual, sort_keys=True) == json.dumps(expected, sort_keys=True),
          'Native progress mismatch')


def inspect(index, expected, *, clean_seed=False):
    # Only the stopped, checkpointed seed may be read without creating WAL
    # sidecars. Recovery must always consult any journals left by SIGKILL.
    uri = index.as_uri() + '?mode=ro'
    if clean_seed:
        check(not any(index.parent.glob(index.name + '-*')), 'Unexpected seed sidecars')
        uri += '&immutable=1'
    with closing(sqlite3.connect(uri, uri=True, timeout=1)) as db:
        check(db.execute('PRAGMA integrity_check').fetchall() == [('ok',)] and
              not db.execute('PRAGMA foreign_key_check').fetchall(), 'Index integrity failure')
        rows = db.execute('''SELECT principal_scope,work_id,edition_id,position_ms,duration_ms,
                            watched,updated_at FROM media_playback_progress''').fetchall()
        check(rows == [tuple(expected.values())], 'Unexpected stored progress')
        # Include schema and all rows, without retaining or printing the dump.
        digest = hashlib.sha256()
        for statement in db.iterdump():
            digest.update(statement.encode() + b'\0')
        return digest.digest()


def refusal(command, env, *, rust):
    result = subprocess.run(command, env=env, capture_output=True, timeout=6)
    if rust:
        check(result.returncode == 75, 'Rust did not report lock contention')
    else:
        check(result.returncode > 0 and b'single-owner lock is held' in result.stdout + result.stderr,
              'Python did not report lock contention')


def fixture_refusal(command, env):
    result = subprocess.run(command, env=env, capture_output=True, timeout=6)
    check(result.returncode == 1 and result.stderr == b'fixture refused\n',
          'Expected Rust fixture rejection')


def rust_turn(command, python, env, *, committed):
    phase = b'committed\n' if committed else b'updated-uncommitted\n'
    child = subprocess.Popen(command, env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    try:
        check(select.select([child.stdout], [], [], 6)[0] and
              child.stdout.read1(64) == phase, 'Unexpected Rust transaction phase')
        refusal(python, env, rust=False)
        check(child.poll() is None, 'Rust owner exited early')
        child.kill()
        check(child.wait(timeout=5) == -signal.SIGKILL, 'Rust kill failed')
    finally:
        if child.poll() is None:
            child.kill()
            child.wait(timeout=5)
        child.stdout.close()


def loaded_reads(fetch, expected):
    start = threading.Barrier(4, timeout=5)

    def worker():
        start.wait()
        for _ in range(5):
            exact(fetch(), expected)
        return 5

    with ThreadPoolExecutor(max_workers=4) as pool:
        workers = [pool.submit(worker) for _ in range(4)]
        return sum(f.result() for f in workers)


def run_case(helper, *, committed):
    if __package__:
        from .qualify_media_loaded_rollback import base, body, owner
    else:
        from qualify_media_loaded_rollback import base, body, owner

    check(helper.is_file(), 'Build cross_owner_fixture first')
    with disposable() as (root, nonce):
        base.validate_isolated_directory(root)
        port = base._free_loopback_port()
        origin = f'http://127.0.0.1:{port}'
        base._run_service(['setup', '--host', '127.0.0.1', '--port', str(port)], root=root, timeout=20)
        settings = base._read_private_env(root / 'media.env')
        index = root / 'state/media-index.sqlite'
        check(settings['OZMA_MEDIA_INDEX_PATH'] == str(index)
              and json.loads(settings['OZMA_MEDIA_SOURCE_ROOTS']) == [str(root / 'media')]
              and settings['OZMA_API_HOST'] == '127.0.0.1' and int(settings['OZMA_API_PORT']) == port
              and not any(k.startswith('OZMA_JELLYFIN_') for k in settings), 'Unsafe setup')
        credentials = (settings['OZMA_MEDIA_SERVICE_LOGIN_USERNAME'],
                       settings['OZMA_MEDIA_SERVICE_LOGIN_PASSWORD'])
        clip = root / 'media' / f'Synthetic {nonce}.mp4'
        digest, _ = base._generate_clip(clip)
        item = hashlib.sha256(f'0\0{clip.name}'.encode()).hexdigest()
        base._run_service(['scan'], root=root, timeout=20)
        env = dict(base._isolated_env(), HOME=str(root), TMPDIR=str(root))
        python = [sys.executable, str(base.SERVICE_SCRIPT), 'run', '--root', str(root)]
        rust = [str(helper.resolve(strict=True)), nonce]
        fixture_refusal(rust, env)  # No disposable marker yet.
        expected = progress(item, committed=True)
        work, edition = expected['work_id'], expected['edition_id']
        with owner(python, env, origin) as (first, client):
            token, user = base._login(client, *credentials)
            offer = body(base._select_offer(client, token, work, edition))['offer']['offer_id']
            seed = body(base._save_progress(client, token, offer, 500, 3000))['progress']
            original = progress(item, timestamp=seed['updated_at'])
            exact(seed, original)
            stat = base._require_private_file(index, 'index')
            marker = dict(disposable_cross_owner_v1=nonce, device=stat.st_dev, inode=stat.st_ino,
                          digest=digest, item=item, updated_at=seed['updated_at'],
                          hold_before_commit=not committed)
            base._write_private_new_file(root / '.disposable-cross-owner', json.dumps(marker).encode())
            refusal(rust, env, rust=True)
            exact(body(base._get_progress(client, token, work, edition))['progress'], seed)
            check(first.poll() is None, 'Python owner exited early')
        marker_path = root / '.disposable-cross-owner'
        marker_path.chmod(0o400)
        try:
            fixture_refusal(rust, env)
        finally:
            marker_path.chmod(0o600)
        before = inspect(index, original, clean_seed=True)
        rust_turn(rust, python, env, committed=committed)
        if not committed:
            expected = original
        after = inspect(index, expected)
        check((before != after) == committed, 'Unexpected committed index changes')
        with owner(python, env, origin) as (last, client):
            token, recovered = base._login(client, *credentials)
            check(user == recovered, 'Identity changed')

            def fetch():
                return body(base._get_progress(client, token, work, edition))['progress']

            reads = loaded_reads(fetch, expected)
            check(last.poll() is None, 'Successor exited early')
        inspect(index, expected)
    return dict(rust_contender_refused=True, python_contender_refused=True,
                rust_commits=int(before != after), rust_sigkill=True,
                successor_gets=reads, position_ms=expected['position_ms'], sqlite_integrity=True)


def run_rehearsal(helper=DEFAULT_HELPER):
    return dict(ok=True, scope='synthetic-linux-same-root', rust_writer_qualified=False,
                after_commit=run_case(helper, committed=True),
                before_commit=run_case(helper, committed=False))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--helper', type=Path, default=DEFAULT_HELPER)
    try:
        print(json.dumps(run_rehearsal(parser.parse_args().helper), sort_keys=True))
    except Exception as exc:
        reason = str(exc) if isinstance(exc, RehearsalError) else type(exc).__name__
        print(json.dumps({'ok': False, 'error': reason}), file=sys.stderr)
        sys.exit(1)
