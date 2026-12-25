import json
import subprocess
import sys
import unittest

from scripts import media_route_coverage as coverage

JOBS = 'workflows/jobs'
ASSETS = [('GET', prefix + path) for prefix in ('', '/emby') for path in (
    '/Items/{item_id}/Images/{image_type}', '/Items/{item_id}/Images/{image_type}/{image_index}',
    '/Videos/{item_id}/hls/{play_session_id}/{hls_session_id}/{asset_path:path}')]
JELLYFIN_EXTRAS = [(method, prefix + '/' + path) for prefix in ('', '/emby')
                   for method, paths in [('POST', ['Sessions/Capabilities/Full']), ('GET', [
                       'DisplayPreferences/{preference_id}', 'Items/{item_id}/Ancestors',
                       'Items/{item_id}/Collections', 'Items/{item_id}/Similar', 'Items/{item_id}/ThemeMedia',
                       'Playback/BitrateTest', 'Sessions', 'Shows/NextUp', 'Studios', 'SyncPlay/List',
                       'Users/{user_id}/Items/{item_id}/Intros'])] for path in paths]
LIBRARY_GETS = [('GET', prefix + '/' + path) for prefix in ('', '/emby') for path in (
    'UserViews', 'Users/{user_id}/Views', 'Items', 'Users/{user_id}/Items', 'Items/{item_id}',
    'Users/{user_id}/Items/{item_id}', 'Items/Latest', 'Items/Filters', 'Items/Filters2',
    'UserItems/Resume', 'UserItems/{item_id}/UserData', 'Users/{user_id}/Items/{item_id}/UserData',
)]
CONNECTIONS = [('GET', '/users/public')] + [
    (method, prefix + '/' + path) for prefix in ('', '/emby')
    for method, paths in [('GET', ('System/Info/Public', 'System/Info', 'System/Endpoint',
                                   'Branding/Configuration', 'QuickConnect/Enabled',
                                   'Users/Public', 'Users/Me', 'Users/{user_id}')),
                          ('POST', ('Users/AuthenticateByName', 'Users/authenticatebyname'))]
    for path in paths
]
NATIVE_POSTS = [
    ('POST', 'control', 'media.control.write'),
    ('POST', 'play', 'media.play.write'),
    ('POST', 'offers/{offer_id}/play', 'media.offers.offer_id.play.write'),
]

NATIVE_READS = [
    ('GET', 'acquisitions', 'media.acquisitions.read'),
    ('GET', 'catalog/artwork/{entity_type}/{entity_id}/{image_type}/{image_index}',
     'media.catalog.artwork.entity_type.entity_id.image_type..1cf2107a'),
    ('GET', 'discovery/seerr', 'media.discovery.seerr.read'),
    ('GET', 'health', 'media.health.admin'),
    ('GET', 'search', 'media.search.read'),
]

PLACEMENT = [
    ('GET', 'placement-policies', 'media.placement-policies.read'),
    ('PUT', 'placement-policies/{policy_id}', 'media.placement-policies.policy_id.write'),
    ('GET', 'optimization-policies', 'media.optimization-policies.read'),
    ('PUT', 'optimization-policies/{policy_id}', 'media.optimization-policies.policy_id.write'),
    ('GET', 'placement-jobs', 'media.placement-jobs.read'),
    ('POST', 'placement-jobs/{job_id}/cancel', 'media.placement-jobs.job_id.cancel.write'),
]

WORKFLOWS = [
    ('GET', JOBS, 'media.workflows.jobs.read'),
    ('POST', JOBS, 'media.workflows.jobs.write'),
    ('GET', JOBS + '/{job_id}', 'media.workflows.jobs.job_id.read'),
    *(('POST', JOBS + '/{job_id}/' + action, f'media.workflows.jobs.job_id.{action}.write')
      for action in ('cancel', 'dispatch', 'reconsider', 'resume')),
]

WATCHES = [
    ('GET', 'watchlist', 'media.watchlist.read'),
    ('POST', 'watchlist', 'media.watchlist.write'),
    ('DELETE', 'watchlist', 'media.watchlist.write'),
    ('GET', 'movie-watches', 'media.movie-watches.read'),
    ('POST', 'movie-watches/{watch_id}/cancel', 'media.movie-watches.watch_id.cancel.write'),
]

IMPORTED = {
    "catalog/collections": "media.catalog.collections.read",
    "catalog/collections/{collection_id}/members": "media.catalog.collections.collection_id.members.read",
    "catalog/library-access": "media.catalog.library-access.read",
    "catalog/identity-candidates/{media_type}/{namespace}/{external_id}":
        "media.catalog.identity-candidates.media_type.namespace..374c08b5",
}


class RouteCoverageTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        report = coverage.inventory(lambda path: (coverage.ROOT / path).read_text(encoding="utf-8"))
        cls.counts = report["counts"]
        cls.rows = {(r["method"], r["path"]): r for r in report["operations"]}

    def test_manifest_and_worker(self):
        self.assertEqual(self.counts["manifest_routes"], 128)
        self.assertEqual(self.counts["manifest_operations"], 130)
        self.assertEqual(self.counts["python_operations"], 137)
        self.assertEqual(self.counts["media"], dict(
            registered_routes=136, registered_operations=138, manifest_registered=130,
            manifest_missing=0, python_registered_outside_manifest=7,
            python_missing=0, fixture_only=1,
        ))
        for row in self.rows.values():
            if row["manifest"]:
                self.assertTrue(row["python"])
                if row["media"]:
                    self.assertEqual(row["manifest"], row["media"])

    def test_variants_and_methods(self):
        offer = coverage.PREFIX + "offers/{offer_id}/content"
        self.assertEqual([k for k, r in self.rows.items() if r["media"] != r["probe"]],
                         [("POST", offer + "-ticket")])
        self.assertEqual(self.counts["probe"], dict(registered_routes=135, registered_operations=137,
                         manifest_registered=129, manifest_missing=1, python_missing=1,
                         python_registered_outside_manifest=7, fixture_only=1))
        for verb in ("GET", "HEAD"):
            self.assertEqual(self.rows[verb, offer]["probe"], "media.offers.offer_id.content.read")
        for prefix in ("", "/emby"):
            self.assertTrue(self.rows["GET", prefix + "/Videos/{item_id}/stream"]["media"])

    def test_jellyfin_extras(self):
        self.assertEqual(len({self.rows[k]['manifest'] for k in JELLYFIN_EXTRAS}), 24)
        for key in JELLYFIN_EXTRAS:
            row = self.rows[key]
            self.assertTrue(row['python'] and row['manifest'])
            self.assertEqual(row['media'], row['manifest'])
            self.assertEqual(row['probe'], row['manifest'])

    def test_jellyfin_assets(self):
        self.assertEqual(len({self.rows[k]['manifest'] for k in ASSETS}), 6)
        for key in ASSETS:
            row = self.rows[key]
            self.assertTrue(row['python'] and row['manifest'])
            self.assertEqual(row['media'], row['manifest'])
            self.assertEqual(row['probe'], row['manifest'])
        self.assertTrue(all(r['media'] for r in self.rows.values() if r['python']))

    def test_jellyfin_library(self):
        self.assertEqual(len({self.rows[k]['manifest'] for k in LIBRARY_GETS}), 24)
        for key in LIBRARY_GETS:
            row = self.rows[key]
            self.assertTrue(row['python'] and row['manifest'])
            self.assertEqual(row['media'], row['manifest'])
            self.assertEqual(row['probe'], row['manifest'])

    def test_jellyfin_connections(self):
        self.assertEqual(len({self.rows[k]['manifest'] for k in CONNECTIONS}), 21)
        self.assertNotIn(('GET', '/emby/users/public'), self.rows)
        for key in CONNECTIONS:
            row = self.rows[key]
            self.assertTrue(row['manifest'] and row['python'])
            for variant in ('media', 'probe'):
                self.assertEqual(row[variant], row['manifest'], key)

    def test_native_posts_and_complete_media_registration(self):
        for method, path, route in NATIVE_POSTS:
            row = self.rows[method, coverage.PREFIX + path]
            self.assertTrue(row['python'])
            for key in ('manifest', 'media', 'probe'):
                self.assertEqual(row[key], route)
        native = [r for (_, path), r in self.rows.items() if path.startswith(coverage.PREFIX) and r['manifest']]
        self.assertEqual(len(native), 43)
        self.assertTrue(all(r['media'] == r['manifest'] for r in native))
        self.assertEqual(sum(bool(r['probe']) for r in native), 42)

    def test_native_gets(self):
        for method, path, route in NATIVE_READS:
            row = self.rows[method, coverage.PREFIX + path]
            self.assertTrue(row['python'])
            for key in ('manifest', 'media', 'probe'):
                self.assertEqual(row[key], route)
        for (method, path), row in self.rows.items():
            if method == 'GET' and path.startswith(coverage.PREFIX) and row['manifest']:
                self.assertEqual(row['media'], row['manifest'])
                self.assertEqual(row['probe'], row['manifest'])

    def test_placement_operations(self):
        for method, path, route in PLACEMENT:
            row = self.rows[method, coverage.PREFIX + path]
            self.assertTrue(row['python'])
            for key in ('manifest', 'media', 'probe'):
                self.assertEqual(row[key], route)

    def test_workflow_operations(self):
        for method, path, route in WORKFLOWS:
            row = self.rows[method, coverage.PREFIX + path]
            self.assertTrue(row['python'])
            for key in ('manifest', 'media', 'probe'):
                self.assertEqual(row[key], route)

    def test_watch_operations(self):
        for method, path, route in WATCHES:
            row = self.rows[method, coverage.PREFIX + path]
            self.assertTrue(row['python'])
            self.assertEqual(row['manifest'], route if path == 'watchlist' else None)
            self.assertEqual(row['media'], route)
            self.assertEqual(row['probe'], route)

    def test_item_puts(self):
        for field in ('identity', 'metadata'):
            path = coverage.PREFIX + 'catalog/items/{provider}/{provider_item_id}/' + field
            row = self.rows['PUT', path]
            self.assertTrue(row['python'])
            for key in ('manifest', 'media', 'probe'):
                self.assertEqual(row[key], f'media.catalog.items.provider.provider_item_id.{field}.write')

    def test_imported_catalog_reads(self):
        for path, route in IMPORTED.items():
            row = self.rows["GET", coverage.PREFIX + path]
            self.assertTrue(row["python"])
            for key in ("manifest", "media", "probe"):
                self.assertEqual(row[key], route)

    def test_discovery_registration(self):
        for path, route in [("offers/{offer_id}/tracks", "media.offers.offer_id.tracks.read"),
                            ("offers/select", "media.offers.select.read"),
                            ("catalog/search", "media.catalog.search.read"),
                            ("catalog/items/{provider}/{provider_item_id}",
                             "media.catalog.items.provider.provider_item_id.read")]:
            row = self.rows["GET", coverage.PREFIX + path]
            self.assertTrue(row["python"])
            for key in ("manifest", "media", "probe"):
                self.assertEqual(row[key], route)

    def test_baseline_predates_discovery_registration(self):
        # CI can use a shallow checkout without the historical commit.
        if subprocess.run(["git", "cat-file", "-e", coverage.BASE + "^{commit}"],
                          cwd=coverage.ROOT, capture_output=True).returncode:
            self.skipTest("baseline history unavailable")
        report = json.loads(subprocess.check_output(
            [sys.executable, "-B", coverage.__file__, "--baseline"], cwd=coverage.ROOT))
        self.assertEqual(report["counts"]["media"]["manifest_registered"], 21)
        self.assertEqual(report["counts"]["probe"]["manifest_registered"], 20)
        baseline = {(r["method"], r["path"]): r for r in report["operations"]}
        for key in CONNECTIONS + LIBRARY_GETS + JELLYFIN_EXTRAS + ASSETS:
            self.assertIsNone(baseline[key]['media'])
            self.assertIsNone(baseline[key]['probe'])
        for method, path, _ in WATCHES + WORKFLOWS + PLACEMENT + NATIVE_READS + NATIVE_POSTS:
            row = baseline[method, coverage.PREFIX + path]
            self.assertIsNone(row['media'])
            self.assertIsNone(row['probe'])
        for field in ('identity', 'metadata'):
            key = 'PUT', coverage.PREFIX + 'catalog/items/{provider}/{provider_item_id}/' + field
            self.assertEqual(baseline[key]['manifest'], self.rows[key]['manifest'])
            self.assertIsNone(baseline[key]['media'])
            self.assertIsNone(baseline[key]['probe'])
        for path in ("offers/{offer_id}/tracks", "offers/select", "catalog/search",
                     "catalog/items/{provider}/{provider_item_id}", *IMPORTED):
            key = "GET", coverage.PREFIX + path
            self.assertEqual(baseline[key]["manifest"], self.rows[key]["manifest"])
            self.assertIsNone(baseline[key]["media"])
            self.assertIsNone(baseline[key]["probe"])

    def test_outside_manifest(self):
        extra = {(verb, path.removeprefix(coverage.PREFIX)): row
                 for (verb, path), row in self.rows.items() if not row["manifest"]}
        self.assertEqual({k for k, r in extra.items() if not r["python"]},
                         {("DELETE", "hls-jobs/{job_id}")})
        self.assertTrue(all(r['media'] for r in extra.values()))
        self.assertEqual({k for k, r in extra.items() if r["python"] and r["media"]}, {
            ("GET", "hls-jobs/{job_id}"), ("GET", "continue-watching"), ("GET", "playback"),
            ("POST", "playback/open"), ("POST", "playback/event"),
            ("GET", "movie-watches"), ("POST", "movie-watches/{watch_id}/cancel"),
        })

    def test_registration_drift_requires_review(self):
        source = (coverage.ROOT / coverage.DISPATCH).read_text(encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "review signed_as"):
            coverage.worker_routes(source.replace(".chain(LOGOUT)", ""), [], "media")

    def test_duplicate_operation_is_ambiguous(self):
        route = dict(id="a", kind="http", methods=["GET"], path="/x")
        with self.assertRaisesRegex(ValueError, "duplicate HTTP operation"):
            coverage.index_routes([route, dict(route, id="b")])
