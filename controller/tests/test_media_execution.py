"""Offline only: real Intent UI, catalogue and router with fake Kodi transport."""
import asyncio
import json
from dataclasses import replace
import tempfile
import unittest
from unittest.mock import AsyncMock

from controller.intent_fulfillment import Declaration, Intent, Status
from controller.display_protocol import action_pb2
from controller.media_execution import (
    EDITION, SEEK, TRACKS, MediaExecution, Observation, PlaybackIdentity,
)
from controller.media_router import MediaRouter, MediaRouterConfig
from controller.tests.test_media_choices import HD, NOW, REQUEST, WORK, offline_fixture


class FakeRouter(MediaRouter):
    def __init__(self):
        super().__init__(MediaRouterConfig(kodi_url='https://receiver.invalid', kodi_user='fixture',
                                           kodi_password='fixture',
                                           receiver_content_origin='https://content.invalid'))
        self._ensure_tv_on = AsyncMock()
        self._ensure_kodi_ready = AsyncMock()
        self.close_picture = AsyncMock()
        self.effects = []
        self.lost = self.ignore = False
        self.on_properties = lambda: None

    async def observe(self):
        self.state = replace(self.state, sequence=self.state.sequence + 1)
        return self.state

    async def _kodi(self, method, params=None):
        state = self.state
        if method == 'Player.GetActivePlayers':
            return [{'type': 'video', 'playerid': state.player}]
        if method == 'Player.GetItem':
            return {'item': {'file': f'https://content.invalid/api/v1/media/offers/{state.identity.offer_id}/content'}}
        if method == 'Player.GetProperties':
            self.on_properties()
            return {'time': {'seconds': state.position}, 'totaltime': {'seconds': state.duration}, 'speed': 1}
        self.effects.append((method, params))
        if self.lost:
            raise TimeoutError('private provider response')
        if self.ignore:
            return 'OK'
        if method == 'Player.SetAudioStream':
            self.state = replace(state, audio={i: k for k, i in state.audio_streams}[params['stream']])
        elif method == 'Player.SetSubtitle':
            value = {i: k for k, i in state.subtitle_streams}.get(params['subtitle'])
            self.state = replace(state, subtitle=value)
        elif method == 'Player.Seek':
            value = params['value']['time']
            self.state = replace(state, position=value['hours']*3600 + value['minutes']*60 + value['seconds'])
        elif method == 'Player.Open':
            self.state = replace(state, identity=self.opened, player=2)
        else:
            raise AssertionError(method)
        return 'OK'


class ExecutionFixture:
    def setup_execution(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.choices, self.index, _, _ = offline_fixture(directory.name)
        self.editions = self.choices.project('alice', WORK, REQUEST, at=NOW)['editions']
        self.router = FakeRouter()
        self.router.state = Observation('session', 1, 1, self.identity(0), 120, 3,
                                        'private-a', None, (('private-a', 0), ('private-b', 7)),
                                        (('private-a', 4),))
        self.router.opened = self.identity(1)
        self.grant = self.permit = True
        self.ticket = AsyncMock(return_value='private-ticket')

    def payload(self, number):
        group = self.editions[number]
        rep = group['representations'][0]
        return dict(edition_id=group['id'], representation_id=rep['id'],
                    audio_id=rep['audio'][1]['id'], subtitle_id=rep['subtitles'][0]['id'])

    def identity(self, number):
        choice = self.choices.submit('alice', WORK, REQUEST, self.payload(number), at=NOW)
        return PlaybackIdentity.from_choice(choice)

    def bind(self, op=TRACKS, **changes):
        intent = Intent(scope='alice', subject=REQUEST.work_id, outcome=op.name,
                        destination='lounge', evidence='provider_readback')
        declaration = Declaration(**intent.model_dump(exclude_none=True), provider='kodi',
                                  operation=op, id='fake', revision='1')
        ref = dict(key='playback', action_id=1, permissions=['media.control'], params={'intent': 'change'})
        kwargs = dict(seat='desk', granted=lambda seat, permission: self.grant,
                      permitted=lambda seat, item: self.permit, choices=self.choices, subject=WORK,
                      request=REQUEST, router=self.router, displayed=self.router.state,
                      observe=self.router.observe, clock=lambda: NOW, ticket=self.ticket,
                      position_seconds=23 if op == SEEK else None, payload=self.payload(int(op == EDITION)))
        return MediaExecution(ref, {'change': intent}, declaration, **(kwargs | changes))

class ExecutionTest(ExecutionFixture, unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.setup_execution()

    async def invoke(self, action):
        return (await action.invoke('desk', lambda: True)).status

    async def test_tracks_once_and_disable(self):
        action = self.bind()
        self.assertIsNone(action.readback)
        results = await asyncio.gather(self.invoke(action), self.invoke(action))
        self.assertCountEqual(results, [Status.FULFILLED, Status.REJECTED])
        self.assertEqual(action.readback, self.router.state)
        self.assertEqual(self.router.effects, [
            ('Player.SetAudioStream', {'playerid': 1, 'stream': 7}),
            ('Player.SetSubtitle', {'playerid': 1, 'subtitle': 4, 'enable': True})])
        off = self.bind(payload=self.payload(0) | {'subtitle_id': None})
        self.assertEqual(await self.invoke(off), Status.FULFILLED)
        self.assertEqual(self.router.effects[-1][1]['subtitle'], 'off')

    async def test_reconciliation_never_replays_or_crosses_a_session(self):
        self.router.ignore = True
        action = self.bind(SEEK)
        self.assertEqual(await self.invoke(action),Status.UNKNOWN)
        calls = list(self.router.effects)
        self.assertIsNone(await action.reconcile('other', lambda: True))
        self.assertIsNone(await action.reconcile('desk', lambda: False))
        self.permit = False
        self.assertIsNone(await action.reconcile('desk', lambda: True))
        self.permit = True
        self.router.state = replace(self.router.state, session='different')
        self.assertIsNone(await action.reconcile('desk', lambda: True))
        self.assertIsNone(action.readback)
        self.assertEqual(self.router.effects,calls)

    async def test_display_choices_are_bound_once(self):
        action = self.bind()
        def message(payload):
            return action_pb2.ActionInvoke(action_id=1,params_json=json.dumps(payload).encode())
        async def apply(payload):
            return (await action.dispatch_choices(message(payload),seat='desk',current=lambda:True)).status
        self.assertEqual(await apply(self.payload(1)),Status.REJECTED)
        self.assertEqual(self.router.effects,[])
        self.assertEqual(await apply(self.payload(0)),Status.FULFILLED)
        self.assertEqual(await apply(self.payload(0)),Status.REJECTED)
        self.assertEqual(len(self.router.effects),2)

    async def test_edition_open_then_tracks_on_new_player(self):
        action = self.bind(EDITION)
        self.assertEqual(await self.invoke(action), Status.FULFILLED)
        self.ticket.assert_awaited_once()
        self.assertEqual(action.readback.identity, self.router.opened)
        self.assertEqual([m for m, _ in self.router.effects],
                         ['Player.Open', 'Player.SetAudioStream', 'Player.SetSubtitle'])
        self.assertEqual(self.router.effects[1][1]['playerid'], 2)

    async def test_seek_and_recheck_at_effect_boundary(self):
        action = self.bind(SEEK)
        self.assertEqual(await self.invoke(action), Status.FULFILLED)
        self.assertEqual(action.readback.position, 23)
        self.router.on_properties = lambda: setattr(self, 'permit', False)
        self.assertNotEqual(await self.invoke(self.bind(SEEK)), Status.FULFILLED)
        self.assertEqual(len(self.router.effects), 1)

    async def test_edition_session_replaced_during_preparation(self):
        action = self.bind(EDITION)
        async def replace_session(*args):
            self.router.state = replace(self.router.state, session='replacement')
            return 'fake-ticket'
        self.ticket.side_effect = replace_session
        self.assertNotEqual(await self.invoke(action), Status.FULFILLED)
        self.assertFalse(self.router.effects)
        self.router._ensure_tv_on.assert_not_awaited()
        self.router._ensure_kodi_ready.assert_not_awaited()
        self.router.close_picture.assert_not_awaited()

    async def test_partial_track_change_stops_on_revocation(self):
        async def observe():
            if self.router.effects:
                self.grant = False
            return await self.router.observe()

        action = self.bind(observe=observe)
        self.assertEqual(await self.invoke(action), Status.UNKNOWN)
        self.assertEqual(await self.invoke(action), Status.REJECTED)
        self.assertEqual(len(self.router.effects), 1)
        self.assertIsNone(action.readback)

    async def test_wrong_session_revision_stale_sample_and_grants(self):
        state = self.router.state
        for stale in [replace(state, session='other'), replace(state, player=2),
                      replace(state, identity=replace(state.identity, revision='old')), state]:
            action = self.bind(observe=AsyncMock(return_value=replace(stale, sequence=2) if stale != state else state))
            self.assertEqual(await self.invoke(action), Status.REJECTED)
        for field in ('grant', 'permit'):
            action = self.bind()
            setattr(self, field, False)
            self.assertNotEqual(await self.invoke(action), Status.FULFILLED)
            setattr(self, field, True)
        action = self.bind()
        self.index.revoke_offer_grant('alice', 'grant-' + HD.source, at=NOW)
        self.assertEqual(await self.invoke(action), Status.REJECTED)
        self.assertFalse(self.router.effects)

    async def test_uncertain_or_ack_only_never_replays(self):
        for lost in (True, False):
            self.router.ignore, self.router.lost = True, lost
            self.router.effects.clear()
            action = self.bind()
            result = await action.invoke('desk', lambda: True)
            self.assertEqual(result.status, Status.UNKNOWN)
            self.assertNotIn('private', result.message)
            self.assertIsNone(action.readback)
            self.assertEqual(await self.invoke(action), Status.REJECTED)
            self.assertEqual(len(self.router.effects), 1)

    async def test_invalid_bindings(self):
        for position in (True, -1, 121, 3.5, None):
            with self.assertRaises(ValueError):
                self.bind(SEEK, position_seconds=position)
        for payload in (self.payload(1), self.payload(0) | {'audio_id': 'private-b'},
                        self.payload(0) | {'player': 1}):
            with self.assertRaises(ValueError):
                self.bind(payload=payload)
        with self.assertRaises(ValueError):
            self.bind(TRACKS.model_copy(update={'revision': '2'}))
        self.assertFalse(self.router.effects)
