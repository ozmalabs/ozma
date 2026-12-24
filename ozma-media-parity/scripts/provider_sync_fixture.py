# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Run the real read-only adapter against the test's IPv4 loopback listener."""
import asyncio
from contextlib import closing
from datetime import datetime, timedelta, timezone
import json
import os
import secrets
import subprocess
from pathlib import Path
import sys
import tempfile
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from controller.jellyfin_catalog import JellyfinCatalogAdapter, JellyfinCatalogError
from controller.media_index import MediaIndex


class Clock(datetime):
    offset = 0

    @classmethod
    def now(cls, tz=None):
        return (cls(2026, 1, 1, 12, tzinfo=timezone.utc) + timedelta(seconds=cls.offset)).astimezone(tz)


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


def prepare_sources(root, index):
    sys.path.append(str(Path(__file__).resolve().parents[2] / 'controller'))
    from controller.media_index import ProviderMediaItem
    media = root / 'media'
    media.mkdir(mode=0o700)
    movie = media / 'movie.mp4'
    subprocess.run(['ffmpeg', '-nostdin', '-v', 'error', '-f', 'lavfi', '-i',
                    'color=c=blue:s=160x90:r=5', '-f', 'lavfi', '-i', 'sine=frequency=440',
                    '-t', '1', '-threads', '1', '-c:v', 'mpeg4', '-c:a', 'aac', str(movie)],
                   timeout=10, check=True)
    (root / 'outside.mp4').write_bytes(movie.read_bytes())
    (media / 'link.mp4').symlink_to(root / 'outside.mp4')
    reference = MediaIndex(root / 'reference.sqlite')
    for target in (index, reference):
        for scope in ('viewer:alice', 'viewer:bob'):
            item = ProviderMediaItem('jellyfin', 'a' * 32, scope, 'Synthetic', 'movie',
                                     'revision-1', {}, release_year=2026, provider_ids={'Tmdb': '101'})
            target.sync('jellyfin', scope, [item], cursor='fixture', completed=True, full_scan=True)
    return reference


def offers(index, now):
    with closing(index._connect()) as db:
        rows = db.execute('SELECT principal_scope,offer_id,grant_id FROM media_offer_grants '
                          'ORDER BY principal_scope,valid_from').fetchall()
        payloads = db.execute('SELECT payload FROM media_delivery_offers ORDER BY principal_scope').fetchall()
        revisions = db.execute('SELECT principal_scope,source_revision FROM provider_media_items '
                               'ORDER BY principal_scope').fetchall()
    grants = []
    for scope, key, grant_id in rows:
        offer = index.get_delivery_offer(scope, key)
        grant = index.get_offer_grant(scope, grant_id, key)
        foreign = 'viewer:bob' if scope == 'viewer:alice' else 'viewer:alice'
        assert index.get_offer_grant(foreign, grant_id, key) is None
        active = index.offer_grant_is_active(scope, key, grant_id, expected_offer=offer, at=now)
        assert not index.offer_grant_is_active(scope, key, grant_id, expected_offer=offer,
                                               at=grant.valid_until)
        grants.append([grant.to_dict(), active])
    return dict(offers=[json.loads(row[0]) for row in payloads], grants=grants, revisions=revisions,
                cursors=[index.get_offer_discovery_position('viewer:' + v) for v in ('alice', 'bob')])


def discover(root, reference, spec):
    from controller.media_catalog_runtime import discover_jellyfin_source_offers
    viewer, port = spec['viewer'], spec['port']
    assert viewer in ('alice', 'bob') and type(port) is int and 1024 <= port <= 65535
    adapter = JellyfinCatalogAdapter(f'http://127.0.0.1:{port}', spec['token'], viewer, timeout_seconds=1)
    Clock.offset += 1
    now = Clock.now(timezone.utc)
    with patch('controller.jellyfin_catalog.datetime', Clock):
        published = asyncio.run(discover_jellyfin_source_offers(
            reference, adapter, principal_scope='viewer:' + viewer,
            allowed_source_roots=(root / 'media',), limit=1, at=now))
    return [len(published), offers(reference, now)]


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
    reference = None
    for command in sys.stdin:
        info = path.lstat()
        assert (info.st_dev, info.st_ino) == identity and info.st_nlink == 1
        index = MediaIndex(path)
        with closing(index._connect()) as db:
            assert db.execute('SELECT run_id FROM ozma_parity_provider_sync').fetchall() == [(run_id,)]
            assert db.execute('PRAGMA foreign_key_check').fetchall() == []
            assert db.execute('SELECT count(*) FROM media_playback_progress').fetchone() == (1,)
        if command == 'sources\n' and reference is None:
            reference = prepare_sources(root, index)
            result = True
        elif command == 'read\n':
            result = {name: observe(index, 'viewer:' + name, []) for name in ('alice', 'bob')}
        elif command == 'offers\n':
            result = offers(index, Clock.now(timezone.utc))
        else:
            assert reference is not None
            result = discover(root, reference, json.loads(command))
        print(json.dumps(result), flush=True)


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
