"""Synthetic catalogue and two independently connected loopback displays."""
import asyncio
from dataclasses import replace
import json
import tempfile
import unittest

from controller.media_continuity import MediaContinuity
from controller.mesh_activity import Endpoint, MeshActivities, SeekableMedia
from controller.mesh_activity_owner import ActivityLink, ActivityOwner, Seat
from controller.tests.test_media_choices import HD, NOW, REQUEST, UHD, WORK, offline_fixture
from controller.tv_home import SPEC


async def send(writer, message):
    writer.write(json.dumps(message).encode() + b'\n')
    await writer.drain()


async def receive(reader):
    return json.loads(await asyncio.wait_for(reader.readuntil(b'\n'), 2))


class ContinuityTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        choices, self.index, _, _ = offline_fixture(directory.name)
        edition = choices.project('alice', WORK, REQUEST, at=NOW)['editions'][0]
        rep = edition['representations'][0]
        self.payload = dict(edition_id=edition['id'], representation_id=rep['id'],
                            audio_id=rep['audio'][1]['id'], subtitle_id=rep['subtitles'][0]['id'])
        self.selection = choices.submit('alice', WORK, REQUEST, self.payload, at=NOW)
        self.time = 0
        self.effects = []
        self.scopes = {'a': 'alice', 'b': 'alice'}
        self.admitted = {'a', 'b'}
        self.mesh = MeshActivities(json.loads(SPEC.read_text()), {'film': 'room'}, clock=lambda: self.time)
        self.owner = ActivityOwner('room', 'film', 'fixture',
                                   lambda seat, key: seat.peer in self.admitted, clock=lambda: self.time,
                                   scope='seek', operation=lambda: self.effects.append('seek') is None)
        self.endpoint = Endpoint('mixed', 'solo', 'home', {'film'}, {'film'}, {'touch'},
                                 occupied=False, capabilities={('film', 'seek', 'touch')})
        for name in ('a', 'b'):
            self.mesh.bind(name, self.endpoint)
        self.media = SeekableMedia(HD, 3720, 6000, 7)
        self.mesh.observe('room', 'film', 1, media=self.media)
        self.a, self.b = [ActivityLink(self.mesh, Seat(n, n), self.owner) for n in ('a', 'b')]
        self.original = self.owner.acquire(self.a.seat, consent=True)
        self.assertTrue(self.a.attach(self.original, consent=True))
        self.gesture = dict(generation=self.mesh.surface('a')['definition']['version'],
                            revision=1, action_id=2, modality='touch', consent=True)
        self.move = MediaContinuity(choices, WORK, REQUEST, scope_for=lambda s: self.scopes[s.peer],
                                    playing=lambda: self.selection, now=lambda: NOW).move

    def intact(self):
        self.assertEqual(self.owner.current(), self.original)
        self.assertIsNone(self.owner.pending)
        self.assertTrue(self.a.reconcile())
        self.assertFalse(self.b.reconcile())
        self.assertEqual(self.mesh.resolve('a', self.gesture['generation'], 2, 'touch', scope='seek'),
                         ('room', 'film'))

    async def connection(self):
        # Bind identities by construction, never by a field sent by a peer.
        connected = asyncio.get_running_loop().create_future()
        server = await asyncio.start_server(lambda r, w: connected.set_result((r, w)), '127.0.0.1', 0)
        self.addAsyncCleanup(server.wait_closed)
        try:
            client = await asyncio.open_connection('127.0.0.1', server.sockets[0].getsockname()[1])
            host = await asyncio.wait_for(connected, 2)
        finally:
            server.close()
        for _, writer in (client, host):
            self.addAsyncCleanup(writer.wait_closed)
            self.addCleanup(writer.close)
        return client, host

    async def test_loopback_presentation_and_partition(self):
        (a_read, a_write), (source_read, source_write) = await self.connection()
        await send(source_write, dict(choice=self.payload, position=self.media.position,
                                      duration=self.media.duration, epoch=self.media.timeline_epoch,
                                      revision=1, generation=self.gesture['generation']))
        current = await receive(a_read)
        await send(a_write, dict(self.gesture, generation=current.pop('generation')))
        gesture = await receive(source_read)

        async def stage(seat, view):
            self.assertEqual(seat, self.b.seat)
            await send(target_write, view)
            return await receive(target_read)

        for partition in (True, False):
            (b_read, b_write), (target_read, target_write) = await self.connection()
            task = asyncio.create_task(self.move(self.a, self.b, self.payload, stage=stage, **gesture))
            staged = await receive(b_read)
            self.assertNotRegex(json.dumps(staged), 'private|alice|grant|https|tmdb')
            view_id = staged.pop('view_id')
            self.assertEqual(staged, current)
            self.assertTrue(self.a.reconcile())
            self.assertIsNone(self.b.binding)
            if partition:
                b_write.close()
                self.assertIsNone(await task)
                self.intact()
                continue
            await send(b_write, dict(view_id=view_id, consent=True, ready=True))
            binding = await task
            self.assertEqual(binding.seat, self.b.seat)
            version = self.mesh.surface('b')['definition']['version']
            await send(target_write, dict(activate=view_id, generation=version))
            activated = await receive(b_read)
            self.assertEqual(activated['activate'], view_id)
            self.assertEqual(self.mesh.activities['film'].media, self.media)
            self.assertEqual((self.selection.audio_track_id, self.selection.subtitle_track_id),
                             ('private-b', 'private-a'))
            self.assertIsNone(self.mesh.resolve('a', gesture['generation'], 2, 'touch', scope='seek'))
            self.assertEqual(self.owner.commit(self.a.seat, self.original, 1), 'denied')
            self.assertEqual(self.b.dispatch(version, 2, 'touch', 1), 'confirmed')
            self.assertEqual(self.b.dispatch(version, 2, 'touch', 1), 'denied')
            self.assertEqual(self.effects, ['seek'])
            self.assertEqual(self.mesh.endpoints['b'].capabilities, self.endpoint.capabilities)

    async def test_loopback_activation_uses_latest_observation(self):
        (reader, writer), (host_reader, host_writer) = await self.connection()
        async def stage(seat, view):
            await send(host_writer, view)
            return await receive(host_reader)
        task = asyncio.create_task(self.move(self.a, self.b, self.payload, stage=stage,
                                             allow_progress=True, **self.gesture))
        view = await receive(reader)
        self.assertIs(view['follow_progress'], True)
        self.assertEqual(view['position'], 3720)
        for revision in (2, 3):
            self.mesh.observe('room', 'film', revision, media=replace(self.media, position=3719+revision))
        await send(writer, dict(view_id=view['view_id'], ready=True, consent=True, follow_progress=True))
        result = await task
        self.assertEqual(result.binding, self.b.binding)
        self.assertFalse(self.a.reconcile())
        version = self.mesh.surface('b')['definition']['version']
        await send(host_writer, dict(result.message(), generation=version))
        self.assertEqual(await receive(reader), dict(activate=view['view_id'], generation=version,
                                                     position=3722, revision=3, epoch=7))
        self.assertFalse(self.effects)

    async def test_progress_requires_opt_in_and_unbroken_observations(self):
        async def stage(seat, view):
            for revision, position in observations:
                self.mesh.observe('room', 'film', revision, media=replace(self.media, position=position))
            return dict(view_id=view['view_id'], ready=True, consent=True, **flags)
        for observations, flags in [([], {}), ([], {'follow_progress': 1}),
                                    ([(3, 3721)], {'follow_progress': True}),
                                    ([(4, 3720), (5, 3722)], {'follow_progress': True})]:
            gesture = self.gesture | dict(revision=self.mesh.activities['film'].revision)
            self.assertIsNone(await self.move(self.a, self.b, self.payload, stage=stage,
                                               allow_progress=True, **gesture))
            self.intact()

    async def test_epoch_change_cancels_progress_transfer(self):
        async def stage(seat, view):
            self.mesh.observe('room', 'film', 2, media=replace(self.media, position=4000, timeline_epoch=8))
            return dict(view_id=view['view_id'], ready=True, consent=True, follow_progress=True)
        self.assertIsNone(await self.move(self.a, self.b, self.payload, stage=stage,
                                           allow_progress=True, **self.gesture))
        self.assertIsNone(self.b.binding)
        self.assertIsNone(self.owner.pending)

    async def test_rejections_and_stale_ack(self):
        previous = None
        for changes in (dict(ready=False), dict(consent=False), dict(ready=1), dict(consent=1),
                        dict(extra=True), dict(view_id='old')):
            async def stage(seat, view):
                nonlocal previous
                result = dict(view_id=view['view_id'], ready=True, consent=True) | changes
                if 'view_id' in changes:
                    result['view_id'] = previous
                previous = view['view_id']
                return result
            self.assertIsNone(await self.move(self.a, self.b, self.payload, stage=stage, **self.gesture))
            self.intact()

    async def test_timeout(self):
        async def stalled(seat, view):
            await asyncio.Event().wait()
        self.assertIsNone(await self.move(self.a, self.b, self.payload, stage=stalled,
                                          timeout=.02, **self.gesture))
        self.intact()

    async def test_no_disclosure_without_existing_grants_or_exact_source(self):
        async def forbidden(*args):
            self.fail('unexpected disclosure')
        for changes in (dict(consent=False), dict(generation=0), dict(revision=0), dict(modality='keyboard')):
            self.assertIsNone(await self.move(self.a, self.b, self.payload, stage=forbidden,
                                              **(self.gesture | changes)))
        self.assertIsNone(await self.move(self.a, self.b, self.payload | dict(subtitle_id=None),
                                          stage=forbidden, **self.gesture))
        self.scopes['b'] = 'bob'
        self.assertIsNone(await self.move(self.a, self.b, self.payload, stage=forbidden, **self.gesture))
        self.scopes['b'] = 'alice'
        for state in (dict(occupied=True),dict(occupied=None),dict(visibility='quiet'),dict(visibility='ambient')):
            self.mesh.bind('b', replace(self.endpoint, **state))
            self.assertIsNone(await self.move(self.a, self.b, self.payload, stage=forbidden, **self.gesture))
        self.mesh.bind('b', replace(self.endpoint, capabilities=frozenset()))
        self.assertIsNone(await self.move(self.a, self.b, self.payload, stage=forbidden, **self.gesture))
        self.intact()

    async def test_recheck_while_staging(self):
        async def stage(seat, view):
            change()
            return dict(view_id=view['view_id'], ready=True, consent=True)
        for change in (lambda: self.mesh.bind('b', self.endpoint),
                       lambda: self.mesh.observe('room', 'film', 2, media=replace(self.media, position=3721)),
                       lambda: self.admitted.remove('b'),
                       lambda: setattr(self, 'time', 11),
                       lambda: self.index.revoke_offer_grant('alice', 'grant-' + HD.source, at=NOW)):
            self.admitted.add('b')
            gesture = self.gesture | dict(revision=self.mesh.activities['film'].revision)
            self.assertIsNone(await self.move(self.a, self.b, self.payload, stage=stage, **gesture))
            self.intact()

    async def test_replaced_timeline_cannot_transfer(self):
        async def replace_timeline(seat, view):
            self.mesh.observe('room', 'film', 2, media=replace(self.media, identity=UHD))
            return dict(view_id=view['view_id'], ready=True, consent=True)
        self.assertIsNone(await self.move(self.a, self.b, self.payload, stage=replace_timeline, **self.gesture))
        self.assertIsNone(self.b.binding)
        self.assertEqual(self.owner.current(), self.original)
