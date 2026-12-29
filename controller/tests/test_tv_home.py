"""Offline TV Home contract checks. No controller or receiver runtime needed."""

import json
import unittest

from controller.tv_home import SPEC, build_tv_home, HomeSession
from unittest.mock import AsyncMock


class HomeSessionTests(unittest.IsolatedAsyncioTestCase):
    async def test_dispatch_filters_and_readback(self):
        from controller.appliance_publish import compile_example
        ops = {k: AsyncMock(return_value=True) for k in ('stock','app:kodi','job','hdmi')}
        allowed = set(ops)
        foreground = AsyncMock(return_value='app:moonfin')
        session = HomeSession(ops, allowed.__contains__, foreground=foreground)
        snapshot = session.show('mixed', audience='shared')
        compile_example(snapshot)
        self.assertEqual(await session.invoke(1,3), 'denied')
        self.assertEqual(await session.invoke(1,2), 'acknowledged')
        foreground.return_value='app:kodi'
        self.assertEqual(await session.invoke(1,2), 'confirmed')
        allowed.remove('app:kodi')
        self.assertEqual(await session.invoke(1,2), 'denied')
        session.show('gaming')
        self.assertEqual(await session.invoke(1,4), 'denied')
        self.assertEqual(await session.invoke(2,4), 'acknowledged')
        self.assertIsNone(session.show('quiet'))
        self.assertEqual(await session.invoke(3,4), 'denied')
        ops['hdmi'].assert_awaited_once_with()
        ops['job'].assert_not_awaited()


class TVHomeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        spec = json.loads(SPEC.read_text(encoding='utf-8'))
        cls.activities = spec['activities']
        cls.profiles = spec['profiles']
        cls.ids = {key: i for i, key in enumerate(cls.activities, 1)}

    def test_native_rows_and_bindings_match_profiles(self):
        for profile, preset in self.profiles.items():
            with self.subTest(profile=profile):
                snapshot = build_tv_home(profile, live=self.activities, action_ids=self.ids,
                                         invoked=True, audience='solo')
                definition = snapshot['definition']
                rows = definition['layout']['children']
                self.assertEqual(definition['layout']['start_action_id'], self.ids[preset['start']])
                self.assertEqual([r['name'] for r in rows], [r['title'] for r in preset['rows']])
                self.assertCountEqual([r['name'] for r in rows], [r['title'] for r in preset['rows']])
                for row in preset['rows']:
                    cards = next(r['children'] for r in rows if r['name'] == row['title'])
                    self.assertCountEqual([c['action_id'] for c in cards], [self.ids[k] for k in row['items']])
                self.assertEqual({f['key'] for f in definition['fields']}, set(snapshot['values']))
                self.assertEqual(len({f['id'] for f in definition['fields']}), len(definition['fields']))
                self.assertIn({'key': 'stock', 'id': self.ids['stock']}, definition['actions'])

    def test_private_entries_removed_before_serialization(self):
        live = {k: {'detail': 'SECRET', 'private': False}
                for k, v in self.activities.items() if v.get('private')}
        live['timer'] = {'label': 'SECRET', 'private': True}
        for audience in ('guest', 'shared'):
            for profile in ('mixed', 'mirror', 'gaming'):
                snapshot = build_tv_home(profile, live=live, audience=audience, action_ids=self.ids)
                self.assertNotIn('SECRET', json.dumps(snapshot))
                for key in live:
                    self.assertNotIn(key + '.label', snapshot['values'])
                    self.assertNotIn(key, [a['key'] for a in snapshot['definition']['actions']])
        with self.assertRaises(ValueError):
            build_tv_home('mixed', audience='typo', action_ids=self.ids)

    def test_quiet_needs_explicit_invocation(self):
        for invoked in (False, 'true', 1):
            self.assertIsNone(build_tv_home('quiet', action_ids={}, invoked=invoked))
        self.assertIsNotNone(build_tv_home('quiet', action_ids={'stock': 4}, invoked=True))

    def test_only_admitted_available_actions_are_bound(self):
        live = {
            'live': {'available': False},
            'guide': {'label': '{live.label}', 'detail': 'Updated', 'action_id': 20, 'params': {'x': 1}},
            'stock': {'label': 'Override'},
        }
        snapshot = build_tv_home('tv', action_ids={'stock': 8, 'live': 7}, live=live, version=3)
        definition = snapshot['definition']
        self.assertEqual(definition['version'], 3)
        self.assertEqual(definition['actions'], [{'id': 8, 'key': 'stock'}])
        self.assertEqual(snapshot['values']['guide.label'], '{live.label}')
        self.assertEqual(snapshot['values']['guide.detail'], 'Updated')
        self.assertEqual(snapshot['values']['live.detail'], 'Unavailable')
        self.assertEqual(snapshot['values']['stock.label'], self.activities['stock']['label'])
        for card in definition['layout']['children'][0]['children']:
            self.assertNotIn('params', card)
            if card.get('action_id') != 8:
                self.assertTrue(card['disabled'])
                self.assertNotIn('action_id', card)

    def test_no_fake_live_readings_and_stable_field_ids(self):
        snapshots = [build_tv_home('mirror', action_ids={'stock': 9}, audience=a)
                     for a in ('solo', 'shared')]
        for snapshot in snapshots:
            self.assertEqual(snapshot['values']['weather.detail'], '')
        personal, shared = [{f['key']: f['id'] for f in s['definition']['fields']} for s in snapshots]
        self.assertLessEqual(shared.items(), personal.items())

    def test_custom_rows_preserve_focus_and_escape(self):
        result = build_tv_home('combine', sections=('tv','gaming'),start='pc',action_ids=self.ids)
        layout = result['definition']['layout']
        self.assertEqual(layout['start_action_id'], self.ids['pc'])
        self.assertEqual([row['name'] for row in layout['children']], ['Television','Play','Controls'])
        self.assertNotIn('desk.label',result['values'])

    def test_invalid_or_missing_escape_fails_closed(self):
        for ids in ({}, {'stock': 1, 'live': 1}, {'stock': True}, {'stock': 0}, {'stock': 2**32}):
            with self.assertRaises(ValueError):
                build_tv_home('tv', action_ids=ids)
        with self.assertRaises(ValueError):
            build_tv_home('tv', action_ids=self.ids, live={'stock': {'available': False}})
