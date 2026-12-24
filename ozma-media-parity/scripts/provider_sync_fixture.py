# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Run the real read-only adapter against the test's IPv4 loopback listener."""
import asyncio
from contextlib import closing
from datetime import datetime, timezone
import json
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
    assert all(token not in repr(rows) for token in tokens) and 'private-sentinel' not in repr(rows)
    items = []
    for key, freshness, revision, raw in rows:
        work = 'movie:tmdb:' + {'a': '101', 'b': '102'}[key]
        items.append([key, freshness, revision, json.loads(raw)['UserData'],
                      index.get_provider_playback_progress(scope, work, key)])
    return dict(state=state, items=items,
                native=index.get_playback_progress(scope, 'movie:tmdb:101', 'jellyfin:a'))


async def run(root, spec):
    port = spec['port']
    assert type(port) is int and 1024 <= port <= 65535
    index = MediaIndex(root / 'synthetic.sqlite')
    adapters = {}
    for viewer in ('alice', 'bob'):
        adapters[viewer] = JellyfinCatalogAdapter(
            f'http://127.0.0.1:{port}', spec[viewer], viewer, page_size=1, max_items=4,
            timeout_seconds=0.5, staging_batch_size=1,
        )
    index.save_playback_progress('viewer:alice', 'movie:tmdb:101', 'jellyfin:a',
                                 899, 1000, at=Clock.now(timezone.utc))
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
    assert len(sys.argv) == 1
    with tempfile.TemporaryDirectory() as directory, \
            patch('controller.jellyfin_catalog.datetime', Clock), patch('controller.media_index.datetime', Clock):
        json.dump(asyncio.run(run(Path(directory), json.load(sys.stdin))), sys.stdout)
