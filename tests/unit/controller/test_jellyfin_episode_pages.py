"""Offline provider-to-catalogue episode regression tests; no server or accounts."""
from __future__ import annotations

import asyncio
from collections import Counter
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest

import httpx
from starlette.requests import Request

from controller.jellyfin_catalog import JellyfinCatalogAdapter, JellyfinCatalogError
from controller.jellyfin_compat import JellyfinCompatibilityRuntime, build_router
from controller.media_index import MediaIndex, StaleCatalogCursor


SCOPE = 'fixture/episodes'
VIEWER = 'synthetic-viewer'
FIELDS = ('SeriesId', 'SeriesName', 'SeasonId', 'SeasonName', 'ParentId',
          'ParentIndexNumber', 'IndexNumber')
PAIR = {'edition-a', 'edition-b'}


def coordinate(row):
    return row['SeriesId'], row['ParentIndexNumber'], row['IndexNumber']


def snapshot():
    # Two series with the same display name. Equal title and coordinates straddle
    # a page boundary; the two provider items even share an external work ID.
    def episode(item_id, title, series, season, number, tvdb):
        parent = f'{series}-s{season}'
        return dict(Type='Episode', Id=item_id, Name=title, SeriesId=series,
                    SeriesName='Example', SeasonId=parent, SeasonName=f'Season {season}',
                    ParentId=parent, ParentIndexNumber=season, IndexNumber=number,
                    ProviderIds={'Tvdb': str(tvdb)}, Path='/synthetic/omitted')

    rows = [episode(f'item-{i:03}', ('A' if i <= 99 else 'Z') + f' {i:03}',
                    'alpha', 1 + (i - 1) // 50, 1 + (i - 1) % 50, 1000 + i)
            for i in range(1, 499) if i != 2]
    rows.append(episode('other-series', 'A 002', 'beta', 1, 2, 9999))
    rows[99:99] = [episode(key, 'Boundary', 'alpha', 1, 2, 1002) for key in sorted(PAIR)]
    assert len(rows) == 500
    return rows + [dict(Id=key, Type='Series', Name='Example', ProviderIds={'Tvdb': tvdb})
                   for key, tvdb in [('alpha', '901'), ('beta', '902')]]


async def sync(index, rows):
    offsets = []

    def respond(request):
        assert request.method == 'GET'
        if request.url.path == '/Users/Me':
            return httpx.Response(200, json={'Id': VIEWER})
        assert request.url.path == '/Items'
        params = request.url.params
        assert params['UserId'] == VIEWER
        assert {'Series', 'Episode'} <= set(params['IncludeItemTypes'].split(','))
        assert set(FIELDS) <= set(params['Fields'].split(','))
        start, limit = int(params['StartIndex']), int(params['Limit'])
        offsets.append(start)
        return httpx.Response(200, json={'Items': rows[start:start + limit],
                                         'TotalRecordCount': len(rows)})

    adapter = JellyfinCatalogAdapter('https://synthetic.invalid', 'fixture', VIEWER,
                                     page_size=100, staging_batch_size=100,
                                     transport=httpx.MockTransport(respond))
    result = await adapter.sync(index, SCOPE)
    assert result.full_scan and result.completed and result.received == len(rows)
    assert offsets == list(range(0, len(rows), 100))
    return result


def request_for(index, query):
    context = SimpleNamespace(authenticated=True, user_id=VIEWER, auth_method='jwt', scopes={'read'})
    state = SimpleNamespace(media_catalog_runtime=(index, None, SCOPE, VIEWER))
    return Request({'type': 'http', 'app': SimpleNamespace(state=state), 'state': {'auth': context},
                    'query_string': str(httpx.QueryParams(query)).encode(), 'path_params': {}})


def native_rows(index):
    rows = []
    cursor = None
    for _ in range(5):
        page = index.browse_page(SCOPE, provider='jellyfin', media_type='episode',
                                 limit=100, cursor=cursor)
        assert len(page.items) == 100
        rows.extend(page.items)
        cursor = page.next_cursor
    assert cursor is None
    return rows


class EpisodePages(unittest.TestCase):
    def setUp(self):
        scratch = TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name).resolve()
        self.db = self.root / 'catalog.sqlite'
        self.index = MediaIndex(self.db)
        self.rows = snapshot()
        asyncio.run(sync(self.index, self.rows))

    def check_index(self):
        expected = {r['Id']: r for r in self.rows if r['Type'] == 'Episode'}
        rows = native_rows(self.index)
        ids = [r['provider_item_id'] for r in rows]
        self.assertEqual(len(set(ids)), 500)
        self.assertEqual(set(ids), set(expected))
        self.assertEqual(set(ids[99:101]), PAIR)
        for row in rows:
            source = expected[row['provider_item_id']]
            self.assertEqual(row['title'], source['Name'])
            self.assertEqual(row['media_type'], 'episode')
            for projection in (row['raw_reference'], row['metadata']):
                self.assertEqual(projection['Id'], source['Id'])
                for field in FIELDS:
                    self.assertEqual(projection[field], source[field])
                self.assertIs(type(projection['IndexNumber']), int)
                self.assertIs(type(projection['ParentIndexNumber']), int)
                self.assertNotIn('Path', projection)
        pair = [r['media_identity'] for r in rows if r['provider_item_id'] in PAIR]
        self.assertEqual(len({r['work_id'] for r in pair}), 1)
        self.assertEqual(len({r['edition_id'] for r in pair}), 2)
        series = self.index.browse_page(SCOPE, provider='jellyfin', media_type='series').items
        self.assertEqual({r['provider_item_id'] for r in series}, {'alpha', 'beta'})
        self.assertFalse(self.index.browse_page('fixture/other').items)
        return ids

    def test_paged_snapshot_and_reordered_rescan(self):
        ids = self.check_index()
        old = self.index.browse_page(SCOPE, provider='jellyfin', media_type='episode', limit=100)
        result = asyncio.run(sync(self.index, self.rows[::-1]))
        self.assertEqual(result.stale_marked, 0)
        self.index = MediaIndex(self.db)
        with self.assertRaises(StaleCatalogCursor):
            self.index.browse_page(SCOPE, provider='jellyfin', media_type='episode',
                                   limit=100, cursor=old.next_cursor)
        self.assertEqual(self.check_index(), ids)

    def test_numeric_coordinates_are_a_multiset_not_an_item_key(self):
        rows = native_rows(self.index)
        coords = [coordinate(r['metadata']) for r in rows]
        counts = Counter(coords)
        self.assertEqual(len(counts), 499)
        self.assertEqual({k: n for k, n in counts.items() if n > 1}, {('alpha', 1, 2): 2})
        self.assertEqual(counts['beta', 1, 2], 1)
        # Season order is independent of the catalog's presentation order.
        numeric = sorted(coords)
        self.assertLess(numeric.index(('alpha', 1, 2)), numeric.index(('alpha', 1, 10)))
        self.assertLess(numeric.index(('alpha', 2, 1)), numeric.index(('alpha', 10, 1)))
        self.assertEqual(numeric.count(('alpha', 1, 2)), 2)

    def test_provider_correction_updates_only_the_addressed_item(self):
        def read(key):
            return self.index.get_catalog_item(SCOPE, 'jellyfin', key)

        before = {key: read(key) for key in PAIR}
        corrected = [dict(row) for row in self.rows]
        changed, = [row for row in corrected if row['Id'] == 'edition-b']
        changed.update(SeasonId='alpha-s11', SeasonName='Season 11', ParentId='alpha-s11',
                       ParentIndexNumber=11, IndexNumber=10)
        asyncio.run(sync(self.index, corrected[::-1]))
        self.assertEqual(len(native_rows(self.index)), 500)
        for key in PAIR:
            row = read(key)
            self.assertEqual(row['media_identity'], before[key]['media_identity'])
            if key == 'edition-a':
                self.assertEqual(row['raw_reference'], before[key]['raw_reference'])
                self.assertEqual(row['source_revision'], before[key]['source_revision'])
            else:
                self.assertNotEqual(row['source_revision'], before[key]['source_revision'])
                for field in FIELDS:
                    self.assertEqual(row['metadata'][field], changed[field])

    def test_repeated_provider_id_is_not_a_coordinate_collision(self):
        broken = [dict(row) for row in self.rows]
        broken[100]['Id'] = broken[99]['Id']  # separate staging batches
        with self.assertRaises(JellyfinCatalogError):
            asyncio.run(sync(self.index, broken))
        # Unavailability can change freshness; never replace the prior two IDs.
        for key in PAIR:
            row = self.index.get_catalog_item(SCOPE, 'jellyfin', key, include_stale=True)
            self.assertEqual(row['raw_reference']['Id'], key)

    def compatibility_pages(self):
        runtime = JellyfinCompatibilityRuntime(user_manager=None, database_path=self.root / 'compat.sqlite')
        endpoint, = [route.endpoint for route in build_router(runtime).routes if route.path == '/Items']
        expected = {row['Id']: row for row in self.rows}
        result = {}
        episode_order = []
        for kind, total in [('Episode', 500), ('Series', 2)]:
            for start in range(0, total, 100):
                req = request_for(self.index, {'IncludeItemTypes': kind, 'Limit': 100, 'StartIndex': start})
                page = json.loads(json.dumps(asyncio.run(endpoint(req))))
                self.assertEqual((page['StartIndex'], page['TotalRecordCount']), (start, total))
                self.assertEqual(len(page['Items']), min(100, total - start))
                for doc in page['Items']:
                    provider, key = runtime.resolve_compat_item_id(VIEWER, SCOPE, doc['Id'])
                    self.assertEqual(provider, 'jellyfin')
                    self.assertNotIn(key, result)
                    result[key] = doc['Id']
                    self.assertNotEqual(key, doc['Id'])
                    self.assertEqual(doc['Type'], kind)
                    self.assertEqual(doc['Name'], expected[key]['Name'])
                    self.assertEqual(doc['ProviderIds'], expected[key]['ProviderIds'])
                    self.assertNotIn('Path', doc)
                    if kind == 'Episode':
                        episode_order.append(key)
                        self.assertIs(type(doc['ParentIndexNumber']), int)
                        self.assertIs(type(doc['IndexNumber']), int)
                        for field in ('SeriesName', 'SeasonName', 'IndexNumber', 'ParentIndexNumber'):
                            self.assertEqual(doc[field], expected[key][field])
                        # Never expose raw provider IDs. A scoped projection is allowed.
                        for field in ('SeriesId', 'SeasonId', 'ParentId'):
                            self.assertNotEqual(doc.get(field), expected[key][field])
        self.assertEqual(set(result), set(expected))
        self.assertEqual(episode_order, [r['provider_item_id'] for r in native_rows(self.index)])
        self.assertEqual(set(episode_order[99:101]), PAIR)
        self.assertEqual(len(set(result.values())), 502)
        self.assertIsNone(runtime.resolve_compat_item_id(VIEWER, 'fixture/other', result['edition-a']))
        return result

    def test_compatibility_ids_and_safe_fields_survive_rescan(self):
        previous = self.compatibility_pages()
        asyncio.run(sync(self.index, self.rows[::-1]))
        self.index = MediaIndex(self.db)
        self.assertEqual(self.compatibility_pages(), previous)
