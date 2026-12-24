# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Run the real read-only adapter against the test's IPv4 loopback listener."""
import asyncio
from contextlib import closing
from datetime import datetime, timezone
import json
import os
import secrets
from pathlib import Path
import sys
import tempfile
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from controller.jellyfin_catalog import JellyfinCatalogAdapter, JellyfinCatalogError
from controller.media_index import MediaIndex


class Clock(datetime):
    @classmethod
    def now(cls, tz=None):
        return cls(2026, 1, 1, 12, tzinfo=timezone.utc).astimezone(tz)


def observe(index, scope, tokens):
    state = index.sync_state('jellyfin', scope)
    with closing(index._connect()) as db:
        for table in ('media_scan_items', 'media_scan_generations'):
            assert db.execute(f'SELECT count(*) FROM {table}').fetchone() == (0,)
        rows = db.execute(
            'SELECT provider_item_id,freshness,source_revision,raw_reference '
            'FROM provider_media_items WHERE principal_scope=? ORDER BY provider_item_id',
            (scope,),
        ).fetchall()
        revision = db.execute('SELECT revision FROM media_scope_revisions WHERE principal_scope=?',
                              (scope,)).fetchone()
        assert revision == ((state['snapshot_revision'],) if state else None)
        catalog = db.execute('SELECT provider_item_id,title,title_key,media_type,release_year,provider_ids,'
                             'raw_reference,observed_at FROM provider_media_items WHERE principal_scope=? '
                             'ORDER BY provider_item_id', (scope,)).fetchall()
    assert all(token not in repr(rows) for token in tokens) and 'private-sentinel' not in repr(rows)
    items = []
    for key, freshness, revision, raw in rows:
        work = 'movie:tmdb:' + {'a': '101', 'b': '102'}[key]
        items.append([key, freshness, revision, json.loads(raw)['UserData'],
                      index.get_provider_playback_progress(scope, work, key)])
    return dict(state=state, items=items, catalog=[[*row[:5], json.loads(row[5]), json.loads(row[6]), row[7]]
                                                 for row in catalog],
                native=index.get_playback_progress(scope, 'movie:tmdb:101', 'jellyfin:a'))


def seed(path):
    index = MediaIndex(path)
    index.save_playback_progress('viewer:alice', 'movie:tmdb:101', 'jellyfin:a',
                                 899, 1000, at=Clock.now(timezone.utc))
    return index


def readback():
    # The Rust parent creates an empty private cwd. Never accept a database path.
    root = Path.cwd()
    assert root.stat().st_mode & 0o777 == 0o700 and not any(root.iterdir())
    os.umask(0o077)
    path = root / 'sync.sqlite'
    index = seed(path)
    run_id = secrets.token_hex(32)
    with closing(index._connect()) as db, db:
        db.execute('CREATE TABLE ozma_parity_provider_sync(run_id TEXT PRIMARY KEY)')
        db.execute('INSERT INTO ozma_parity_provider_sync VALUES(?)', (run_id,))
        for action in ('INSERT', 'UPDATE', 'DELETE'):
            db.execute(f"CREATE TRIGGER forbid_native_{action} BEFORE {action} ON media_playback_progress "
                       "BEGIN SELECT RAISE(ABORT, 'unexpected native progress mutation'); END")
    identity = path.stat().st_dev, path.stat().st_ino
    print(run_id, flush=True)
    for command in sys.stdin:
        assert command == 'read\n'
        info = path.lstat()
        assert (info.st_dev, info.st_ino) == identity and info.st_nlink == 1
        index = MediaIndex(path)
        with closing(index._connect()) as db:
            assert db.execute('SELECT run_id FROM ozma_parity_provider_sync').fetchall() == [(run_id,)]
            assert db.execute('PRAGMA foreign_key_check').fetchall() == []
            assert db.execute('SELECT count(*) FROM media_playback_progress').fetchone() == (1,)
        print(json.dumps({name: observe(index, 'viewer:' + name, []) for name in ('alice', 'bob')}), flush=True)


async def run(root, spec):
    port = spec['port']
    assert type(port) is int and 1024 <= port <= 65535
    index = seed(root / 'synthetic.sqlite')
    adapters = {}
    for viewer in ('alice', 'bob'):
        adapters[viewer] = JellyfinCatalogAdapter(
            f'http://127.0.0.1:{port}', spec[viewer], viewer, page_size=1, max_items=4,
            timeout_seconds=0.5, staging_batch_size=1,
        )
    results = []
    tokens = [adapter.token for adapter in adapters.values()]
    for viewer, full in spec['steps']:
        adapter = adapters[viewer]
        sync = adapter.sync if full else adapter.sync_incremental
        try:
            result = await sync(index, 'viewer:' + viewer)
            summary = [result.full_scan, result.received, result.stale_marked]
        except JellyfinCatalogError as exc:
            assert all(token not in str(exc) for token in tokens) and 'private-sentinel' not in str(exc)
            summary = None
        results.append(dict(result=summary, **{
            name: observe(index, 'viewer:' + name, tokens) for name in adapters
        }))
    return results


if __name__ == '__main__':
    if sys.argv[1:] == ['readback']:
        readback()
        raise SystemExit
    assert len(sys.argv) == 1
    with tempfile.TemporaryDirectory() as directory, \
            patch('controller.jellyfin_catalog.datetime', Clock), patch('controller.media_index.datetime', Clock):
        json.dump(asyncio.run(run(Path(directory), json.load(sys.stdin))), sys.stdout)
