import asyncio
from dataclasses import replace
import json
import subprocess
import unittest

from controller.display_protocol import action_pb2, decode_action_invoke
from controller.intent_fulfillment import Declaration, Intent, Operation, Result, Status
from controller.mesh_activity import Endpoint, MeshActivities, SeekableMedia
from controller.ozma_media import MediaId
from controller.mesh_activity_owner import ActivityLink, ComposedOwner, Seat
from controller.mesh_manipulation import ManipulationAction, ManipulationSession
from controller.tv_home import SPEC
from controller.appliance_publish import compile_example
from controller.media_publication import AdjustmentPublication, ComposedAdjustment, IntentRegistrations
from controller.display_protocol import encode_frame


def invoke(raw, number=41, **fields):
    message = action_pb2.ActionInvoke(action_id=number, params_json=raw, **fields)
    return decode_action_invoke(message.SerializeToString())


class AdjustmentFixture:
    def setup_adjustments(self):
        self.now = 0
        self.granted = self.admitted = self.permitted = True
        self.calls = []
        self.response = Status.FULFILLED
        self.setup_link('lights', 'brightness')

    def setup_link(self, key, scope, *, epoch=None, presets=None, audience='solo', combined=False, number=41):
        def clock():
            return self.now

        if number == 41:
            keys = {'lights', 'timer'} if combined else {key}
            spec = json.loads(SPEC.read_text())
            caps = {(key, scope, 'touch')}
            if combined:
                caps.add(('timer', 'duration', 'touch'))
            if combined == 'three':
                keys.add('lighting')
                caps.add(('lighting', 'brightness', 'touch'))
                spec['activities']['lighting'] = dict(spec['activities']['lights'], label='Desk lamp')
                spec['profiles']['mixed']['rows'][-1]['items'].append('lighting')
            self.mesh = MeshActivities(spec, dict.fromkeys(keys, 'room'), clock=clock)
            self.endpoint = Endpoint('mixed', audience, 'home', keys, keys, {'touch', 'keyboard'},
                                     occupied=False, capabilities=caps)
            self.mesh.bind('panel', self.endpoint)
        self.mesh.observe('room', key, 1, level=35, duration=300 if key == 'timer' else None,
                          media=SeekableMedia(MediaId('fixture','movie','cut-a'),3720,6000,epoch) if scope=='seek' else None)
        op = Operation(contract='fixture', name=scope, revision='1')
        intent = Intent(scope='room', outcome='adjust', subject=key, evidence='accepted')
        declarations = [Declaration(**intent.model_dump(exclude_none=True), operation=op,
                                    provider=name, id=name, revision='1') for name in ('one', 'two')]
        action = ManipulationAction(dict(key='desk_brightness' if key == 'lighting' else scope,
                                         action_id=number, params={'intent': 'adjust'},
                                         permissions=['write']), {'adjust': intent}, declarations,
                                    {op: self.handle}, granted=lambda seat, p: self.granted,
                                    permitted=lambda seat, d: self.permitted, presets=presets)
        self.owner = ComposedOwner('room', key, 'instance', lambda *args: self.admitted,
                                   {scope: action}, clock=clock)[scope]
        self.link = ActivityLink(self.mesh, Seat('local', 'panel'), self.owner)
        binding = self.owner.acquire(self.link.seat, consent=True)
        if not self.link.attach(binding, consent=True):
            raise AssertionError('Fixture link not admitted')
        self.version = self.mesh.surface('panel')['definition']['version']

    def start(self, revision=1, modality='touch', ttl=10, **options):
        return ManipulationSession(self.link, generation=self.version, action_id=41,
                                   modality=modality, revision=revision, ttl=ttl, **options)

    async def handle(self, item, value):
        self.calls.append((item.provider, value))
        if self.response is None:
            raise TimeoutError()
        if isinstance(self.response, asyncio.Event):
            self.response.set()
            await asyncio.Future()
        return Result(self.response, 'synthetic')

class Manipulations(AdjustmentFixture, unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.setup_adjustments()

    def reading_steps(self, actual=600, audience='solo'):
        self.setup_link('lights', 'brightness', combined=True, audience=audience)
        light = self.link
        self.setup_link('timer', 'duration', number=42)

        async def read_light():
            self.mesh.observe('room', 'lights', 2, level=80)

        async def read_timer():
            self.mesh.observe('room', 'timer', 2, duration=actual)

        return [(light, 80, read_light), (self.link, 600, read_timer)]

    async def test_composed_activity_order_and_repeated_scope(self):
        for targets in [('lighting', 'lights'), ('timer', 'lighting', 'lights')]:
            steps = {}
            for number, (key, value) in enumerate([('lights', 75), ('timer', 60), ('lighting', 10)], 41):
                self.setup_link(key, 'duration' if key == 'timer' else 'brightness', combined='three', number=number)

                async def read(key=key, value=value):
                    self.mesh.observe('room', key, 2, **{'duration' if key == 'timer' else 'level': value})

                steps[key] = (self.link, value, read)
            binding = ComposedAdjustment('Study', [steps[key] for key in targets], modality='touch')
            snapshot = binding.snapshot()
            frame, _ = compile_example(snapshot)
            review = snapshot['definition']['layout']['pages']['review']
            self.assertEqual([row['children'][0]['label'] for row in review['children'][:-1]],
                             [f"{i}. {self.mesh.spec['activities'][key]['label']}" for i, key in enumerate(targets, 1)])
            event = action_pb2.InteractionEvent(node_id=1, target_id=snapshot['definition']['id'],
                action=action_pb2.ActionInvoke(action_id=1, idempotency_key=99))
            self.assertEqual(await binding.dispatch(frame, encode_frame('interaction_event', event), lambda: True),
                             'confirmed')
            self.assertEqual(self.calls, [('one', steps[key][1]) for key in targets])
            self.calls.clear()
            compile_example(binding.report())

    def test_composed_rejects_unsafe_steps(self):
        steps = self.reading_steps()
        for invalid in (steps[:1], steps * 3, steps + steps[:1], [steps[0], (self.link, True, steps[1][2])]):
            with self.assertRaises(ValueError):
                ComposedAdjustment('Reading', invalid, modality='touch')
        with self.assertRaises(PermissionError):
            ComposedAdjustment('Reading', [steps[0], self.reading_steps()[1]], modality='touch')
        self.setup_link('film', 'seek')
        with self.assertRaises(ValueError):
            ComposedAdjustment('Reading', [steps[0], (self.link, 10, steps[1][2])], modality='touch')
        self.assertFalse(self.calls)

    async def test_composed_audience_change_stops_and_withholds_report(self):
        steps = self.reading_steps()

        async def read():
            self.mesh.observe('room', 'lights', 2, level=80)
            self.mesh.endpoints['panel'] = replace(self.endpoint, audience='shared')

        steps[0] = (steps[0][0], 80, read)
        binding = ComposedAdjustment('Reading', steps, modality='touch')
        snapshot = binding.snapshot()
        frame, _ = compile_example(snapshot)
        event = action_pb2.InteractionEvent(node_id=1, target_id=snapshot['definition']['id'],
            action=action_pb2.ActionInvoke(action_id=1, idempotency_key=99))
        self.assertEqual(await binding.dispatch(frame, encode_frame('interaction_event', event), lambda: True),
                         'unknown')
        self.assertEqual(self.calls, [('one', 80)])
        self.assertIsNone(binding.report())

    async def test_composed_preflight_and_partial_outcomes(self):
        with self.assertRaises(PermissionError):
            ComposedAdjustment('Reading', self.reading_steps(audience='shared'), modality='touch')
        steps = self.reading_steps()
        self.permitted = False
        blocked = ComposedAdjustment('Reading', steps, modality='touch')
        self.assertIn('No eligible provider', str(blocked.snapshot()))
        self.assertFalse(blocked.snapshot()['definition']['actions'])
        self.permitted = True
        for case in ('stale', 'changed', 'unobserved', 'revoked'):
            steps = self.reading_steps()
            async def observe():
                self.assertIsNone(binding.report())
                if case != 'unobserved':
                    self.mesh.observe('room', 'lights', 2, level=80)
                if case == 'changed':
                    self.mesh.observe('room', 'timer', 2, duration=301)
                if case == 'revoked':
                    self.link.authority.operation.permitted = lambda *_: False
            steps[0] = (steps[0][0], 80, observe)
            binding = ComposedAdjustment('Reading', steps, modality='touch')
            snapshot = binding.snapshot()
            review = snapshot['definition']['layout']['pages']['review']
            cancel, apply = review['children'][-1]['children']
            self.assertEqual(cancel['text'], 'Dismiss')
            self.assertEqual(apply['action_id'], 1)
            self.assertIn('No request sent', str(snapshot['definition']['layout']['pages']['dismissed']))
            self.assertIn('Current 35%', str(review))
            self.assertIn('Requested 80%', str(review))
            self.assertEqual(cancel['navigate'], 'dismissed')
            self.assertNotIn('action_id', cancel)
            frame, _ = compile_example(snapshot)
            if case == 'stale':
                self.mesh.observe('room', 'timer', 2, duration=301)
            event = action_pb2.InteractionEvent(node_id=1, target_id=snapshot['definition']['id'],
                action=action_pb2.ActionInvoke(action_id=1, idempotency_key=99, params_json=b'{"duration":1}'))
            self.assertEqual(await binding.dispatch(frame, encode_frame('interaction_event', event), lambda: True), 'denied')
            event.action.params_json = b'{}'
            result = await binding.dispatch(frame, encode_frame('interaction_event', event), lambda: True)
            self.assertEqual(result, 'denied' if case == 'stale' else 'unknown')
            self.assertEqual(self.calls, [] if case == 'stale' else [('one', 80)])
            self.calls.clear()
            report = str(binding.report())
            self.assertIn('Skipped', report)
            self.assertIn('Requested 10:00', report)
            if case in ('changed', 'stale'):
                self.assertIn('Observed 5:01', report)
            self.assertIn(dict(unobserved='Earlier step stopped', changed='Observation changed',
                               stale='Preflight failed', revoked='No eligible provider')[case], report)

    async def test_composed_reading(self):
        from controller.appliance_publish import Publications
        from controller.appliance_timer_access import TimerAccess
        access = TimerAccess(':memory:', lambda: self.now)
        self.addCleanup(access.db.close)
        token, code = access.pair()
        access.grant(code, 'remote', 60)
        digest = access.digest(token)
        pubs, registry = Publications(access), IntentRegistrations()
        for actual, expected in [(600, 'confirmed'), (599, 'unknown')]:
            binding = ComposedAdjustment('Reading', self.reading_steps(actual), modality='touch')
            snapshot = binding.snapshot()
            pubs.change('publish', snapshot, seconds=15)
            generation, frame, data = pubs.current(digest)
            registry.register(digest, generation, binding)
            event = action_pb2.InteractionEvent(node_id=1, target_id=snapshot['definition']['id'],
                action=action_pb2.ActionInvoke(action_id=1, idempotency_key=99, params_json=b'{}'))
            raw = encode_frame('interaction_event', event)
            current = lambda: registry(digest, generation) is binding
            self.assertFalse(self.calls)
            result = await binding.dispatch(frame, raw, current)
            self.assertEqual(result, expected)
            self.assertEqual(await binding.dispatch(frame, raw, current), 'denied')
            self.assertEqual(self.calls, [('one', 80), ('one', 600)])
            self.calls.clear()
            report = binding.report()['definition']
            self.assertFalse(report['actions'])
            self.assertIn('Confirmed', str(report))
            self.assertIn('Requested 10:00', str(report))
            self.assertIn('Observed 10:00' if actual == 600 else 'Observed 9:59', str(report))
            self.assertIn('2 of 2 confirmed' if actual == 600 else '1 of 2 confirmed', report['layout']['name'])
            self.assertTrue(await registry.refresh(pubs, (digest, generation, frame, data), binding, result, current))
            self.assertFalse(current())

    def test_presets_stay_with_the_authorised_seat(self):
        rows = [dict(label='Reading',value=80),dict(label='Evening',value=30)]
        seen = []
        def provide(seat,slot):
            seen.append((seat,slot))
            return rows
        self.setup_link('lights','brightness',presets=provide)
        def project():
            snap = self.mesh.surface('panel')
            compile_example(snap)
            return snap['definition']['meta']['ozma_ir']['composition'].get('presets',{}).get('41')
        original = project()
        self.assertEqual(original,rows)
        self.assertEqual(seen[-1],(self.link.seat,('lights','brightness')))
        for invalid in [True,101,-1,4.5,'40',80]:
            rows[1]['value']=invalid
            self.assertEqual(project(),[])
        self.assertEqual(original[1]['value'],30)
        rows[1]['value']=30
        rows[1]['url']='private'
        self.assertEqual(project(),[])
        self.granted=False
        seen.clear()
        self.assertIsNone(project())
        self.assertFalse(seen)
        self.granted=True
        self.setup_link('lights','brightness',presets=provide,audience='shared')
        self.assertIsNone(project())
        self.assertFalse(seen)

    async def test_paired_adjustment_requires_independent_readback(self):
        from controller.appliance_publish import Publications
        from controller.appliance_timer_access import TimerAccess
        access = TimerAccess(':memory:',lambda:self.now)
        self.addCleanup(access.db.close)
        token, code = access.pair()
        access.grant(code,'remote',60)
        digest = access.digest(token)
        pubs, registry = Publications(access), IntentRegistrations()
        for key,param,reading,requested,actual,expected in [
                ('lights','brightness','level',65,65,'confirmed'),
                ('timer','duration','duration',600,599,'unknown'),
                ('lights','brightness','level',65,None,'unknown')]:
            self.setup_link(key,param)
            async def observe():
                if actual is not None:
                    self.mesh.observe('room',key,2,**{reading:actual})
                return requested  # A callback return is not an observation.
            binding = AdjustmentPublication(self.link,modality='touch',read_owner=observe)
            snapshot = binding.snapshot()
            pubs.change('publish',snapshot,seconds=15)
            generation, frame, data = pubs.current(digest)
            registry.register(digest,generation,binding)
            event = action_pb2.InteractionEvent(node_id=41,target_id=snapshot['definition']['id'],
                action=action_pb2.ActionInvoke(action_id=41,idempotency_key=99,
                    params_json=json.dumps({param:requested}).encode()))
            raw = encode_frame('interaction_event',event)
            current = lambda: registry(digest,generation) is binding
            result = await binding.dispatch(frame,raw,current)
            self.assertEqual(result,expected)
            self.assertEqual(await binding.dispatch(frame,raw,current),'denied')
            self.assertEqual(self.calls.pop(),('one',requested))
            self.assertFalse(self.calls)
            refreshed = await registry.refresh(pubs,(digest,generation,frame,data),binding,result,current)
            self.assertEqual(refreshed,actual is not None)
            if refreshed:
                successor = registry(digest,generation+1).snapshot()
                self.assertEqual(successor['values'][key+'.'+reading],actual)
                self.assertEqual(successor['definition']['meta']['ozma_ir']['composition']['observed_after'],
                                 snapshot['definition']['id'])

    async def test_paired_adjustment_stale_and_revoked(self):
        async def revoked():
            self.granted = False
            self.mesh.observe('room','lights',2,level=70)
        for stale in (True,False):
            self.setup_link('lights','brightness')
            binding = AdjustmentPublication(self.link,modality='touch',read_owner=revoked)
            snapshot = binding.snapshot()
            frame,_ = compile_example(snapshot)
            if stale:
                self.mesh.observe('room','lights',2,level=55)
            event = action_pb2.InteractionEvent(node_id=41,target_id=snapshot['definition']['id'],
                action=action_pb2.ActionInvoke(action_id=41,idempotency_key=3,params_json=b'{"brightness":70}'))
            result = await binding.dispatch(frame,encode_frame('interaction_event',event),lambda:True)
            self.assertEqual(result,'denied' if stale else 'unknown')
            self.assertIsNone(binding.readback)
        self.assertEqual(self.calls,[('one',70)])

    def test_only_authorised_controls_expose_declared_readback(self):
        for key, param, field, value in [('lights','brightness','lights.level',35),('timer','duration','timer.duration',300)]:
            self.setup_link(key,param)
            snapshot = self.mesh.surface('panel')
            compile_example(snapshot)
            doc = snapshot['definition']
            self.assertEqual(doc['actions'][0]['params_schema'],{param:'uint'})
            hint = doc['meta']['ozma_ir']['composition']['adjustments']['41']
            self.assertEqual((hint['field'],hint['param'],snapshot['values'][field]),(field,param,value))
            self.mesh.observe('room',key,2)
            self.assertFalse(self.mesh.surface('panel')['definition']['actions'])

    async def test_local_preview_and_independent_observation(self):
        session = self.start()
        for value in range(101):
            self.assertTrue(session.preview(value))
        self.assertEqual(session.draft, 100)
        self.assertEqual(session.observed, (1, 35))
        self.assertEqual(self.calls, [])
        self.assertIsNone(session.ack)
        self.assertEqual((await session.commit(sequence=1)).status, Status.FULFILLED)
        self.assertEqual(session.observed, (1, 35))
        self.assertEqual((await session.commit(sequence=2)).status, Status.REJECTED)
        self.mesh.observe('room', 'lights', 2, level=76)
        self.assertEqual(session.observed, (2, 76))
        self.assertEqual(session.ack.status, Status.FULFILLED)
        self.assertEqual(self.calls, [('one', 100)])

    async def test_seek_is_bound_to_the_observed_cut(self):
        self.setup_link('film','seek')
        session = self.start()
        self.assertEqual(session.observed,(1,3720))
        for invalid in (-1,6001,True,2.5,'0'):
            self.assertFalse(session.preview(invalid))
        self.assertTrue(session.preview(0))
        self.assertEqual(self.calls,[])
        result = await session.dispatch_invoke(invoke(b'{"seek":4000}'),sequence=1)
        self.assertEqual(result.status, Status.FULFILLED)
        self.assertEqual(session.observed,(1,3720))
        self.mesh.observe('room','film',2,media=SeekableMedia(MediaId('fixture','movie','cut-a'),3999,6000))
        self.assertEqual(session.observed,(2,3999))
        pending = self.start(revision=2)
        pending.preview(15)
        self.mesh.observe('room','film',3,media=SeekableMedia(MediaId('fixture','movie','cut-b'),0,6000))
        self.assertEqual((await pending.commit(sequence=2)).status,Status.REJECTED)
        self.assertEqual(self.calls,[('one',4000)])
        self.assertIsNone(session.observed)

    def test_progress_requires_explicit_seek_epoch(self):
        with self.assertRaises(ValueError):
            self.start(allow_progress=True)
        self.setup_link('film', 'seek')
        with self.assertRaises(PermissionError):
            self.start(allow_progress=True)
        for epoch in (True, 0, -1, 1.5, '1'):
            with self.assertRaises(ValueError):
                replace(self.mesh.activities['film'].media, timeline_epoch=epoch)

    def test_preview_lookup_requires_visible_admitted_control(self):
        self.setup_link('film','seek',epoch=3)
        calls=[]
        def previews(identity,duration):
            calls.append(identity)
            return [dict(start_ms=0,end_ms=1000,asset='1'*64)]
        self.mesh.surface('panel',previews_for=previews)
        self.assertEqual(len(calls),1)
        self.mesh.endpoints['panel']=replace(self.endpoint,artwork=False)
        snap=self.mesh.surface('panel',previews_for=previews)
        self.assertNotIn('previews',str(snap))
        self.mesh.endpoints['panel']=replace(self.endpoint,occupied=True)
        self.assertIsNone(self.mesh.surface('panel',previews_for=previews))
        self.assertEqual(len(calls),1)

    async def test_seek_progress_preserves_only_opted_in_drafts(self):
        self.setup_link('film', 'seek', epoch=7)
        strict = self.start()
        first, second = self.start(allow_progress=True), self.start(allow_progress=True)
        for session in (strict, first, second):
            self.assertTrue(session.preview(1200))
        media = self.mesh.activities['film'].media
        for revision in (2, 3):
            self.mesh.observe('room', 'film', revision, media=replace(media, position=3719 + revision))
        with self.assertRaises(PermissionError):
            self.start(allow_progress=True)
        self.assertEqual(strict.state, 'stale')
        self.assertEqual(first.observed, (3, 3722))
        self.assertEqual(first.draft, 1200)
        self.assertEqual((await first.commit(sequence=1)).status, Status.FULFILLED)
        self.assertEqual(first.observed, (3, 3722))
        self.assertEqual((await second.commit(sequence=2)).status, Status.REJECTED)
        self.assertEqual(self.calls, [('one', 1200)])

    async def test_seek_progress_cannot_bridge_discontinuities(self):
        for revision, changes in [(3, {}), (2, dict(position=0)), (2, dict(duration=6001)),
                                  (2, dict(timeline_epoch=8)), (2, dict(timeline_epoch=None)),
                                  (2, dict(identity=MediaId('fixture', 'movie', 'cut-b')))]:
            with self.subTest(revision=revision, changes=changes):
                self.setup_link('film', 'seek', epoch=7)
                session = self.start(allow_progress=True)
                session.preview(100)
                media = self.mesh.activities['film'].media
                self.mesh.observe('room', 'film', revision, media=replace(media, **changes))
                self.mesh.observe('room', 'film', revision + 1, media=replace(media, position=3722))
                self.assertEqual((await session.commit(sequence=1)).status, Status.REJECTED)
                self.assertEqual(session.state, 'stale')
                self.assertIsNone(session.draft)
        self.assertEqual(self.calls, [])

    async def test_progress_does_not_renew_control(self):
        for change in (lambda: self.mesh.surface('panel'), lambda: self.link.disconnect(),
                       lambda: setattr(self, 'now', 15), lambda: setattr(self, 'granted', False),
                       lambda: self.mesh.owners.update(film='other')):
            with self.subTest(line=change.__code__.co_firstlineno):
                self.now, self.granted = 0, True
                self.setup_link('film', 'seek', epoch=7)
                session = self.start(ttl=60, allow_progress=True)
                session.preview(100)
                media = self.mesh.activities['film'].media
                self.mesh.observe('room', 'film', 2, media=replace(media, position=3721))
                change()
                self.assertEqual((await session.commit(sequence=1)).status, Status.REJECTED)
                self.assertEqual(session.state, 'stale')
        self.assertEqual(self.calls, [])

    async def test_seek_control_transfer_keeps_presentation_independent(self):
        self.setup_link('film', 'seek', epoch=7)
        self.mesh.bind('screen', replace(self.endpoint, control=set(), capabilities=set(), inputs=set()))
        self.mesh.bind('phone', self.endpoint)
        phone = ActivityLink(self.mesh, Seat('remote', 'phone'), self.owner)
        source = self.start(allow_progress=True)
        source.preview(99)
        self.assertIsNone(self.owner.acquire(phone.seat, consent=True))
        self.assertFalse(self.mesh.surface('phone')['definition']['actions'])
        offer = self.owner.prepare(self.link.seat, self.link.binding, phone.seat)
        self.assertIsNone(self.owner.accept(phone.seat, offer, ready=True, consent=False))
        self.assertEqual(source.draft, 99)
        offer = self.owner.prepare(self.link.seat, self.link.binding, phone.seat)
        binding = self.owner.accept(phone.seat, offer, ready=True, consent=True)
        self.assertTrue(phone.attach(binding, consent=True))
        version = self.mesh.surface('phone')['definition']['version']
        target = ManipulationSession(phone, generation=version, action_id=41, modality='touch',
                                     revision=1, allow_progress=True)
        self.assertIsNone(target.draft)
        self.assertTrue(target.preview(1500))
        self.assertEqual((await source.commit(sequence=1)).status, Status.REJECTED)
        self.assertFalse(self.mesh.surface('panel')['definition']['actions'])
        media = self.mesh.activities['film'].media
        self.mesh.observe('room', 'film', 2, media=replace(media, position=3721), detail='Playing')
        screen = self.mesh.surface('screen')
        self.assertFalse(screen['definition']['actions'])
        self.assertIn('Playing', screen['values'].values())
        self.mesh.dismiss('screen')
        self.assertEqual(target.observed, (2, 3721))
        self.assertEqual((await target.commit(sequence=1)).status, Status.FULFILLED)
        self.assertEqual(self.calls, [('one', 1500)])

    def test_seek_projection(self):
        self.setup_link('film','seek')
        chapters=[dict(start_ms=0,end_ms=6000000,title='Climb')]
        snapshot=self.mesh.surface('panel',chapters_for=lambda identity,duration: chapters)
        compile_example(snapshot)
        self.assertEqual(snapshot['values']['film.position'],3720)
        hint=snapshot['definition']['meta']['ozma_ir']['composition']['adjustments']['41']
        self.assertEqual(hint,dict(field='film.position',param='seek',min=0,max=6000,step=1,unit='s',chapters=chapters))
        self.assertNotIn('cut-a',str(snapshot))
        self.assertFalse(self.mesh.surface('panel')['definition']['actions'][0]['params_schema'].get('duration'))

    async def test_seek_rechecks_revision_and_requires_media(self):
        self.setup_link('film','seek')
        session = self.start()
        self.assertTrue(session.preview(4000))
        self.mesh.observe('room','film',2,media=SeekableMedia(MediaId('fixture','movie','cut-a'),3721,6000))
        self.assertEqual((await session.commit(sequence=1)).status,Status.REJECTED)
        self.assertEqual(self.calls,[])
        self.mesh.observe('room','film',3,detail='Unavailable')
        self.assertEqual(self.mesh.surface('panel')['definition']['actions'],[])
        for position,duration in [(0,0),(True,5),(1,1.5),(16,15),(-1,30),(1,2**32)]:
            with self.assertRaises(ValueError):
                SeekableMedia(MediaId('fixture','movie','cut-a'),position,duration)

    async def test_timer_duration_is_not_remaining_percentage(self):
        self.setup_link('timer', 'duration')
        session = self.start()
        self.assertEqual(session.observed, (1, 300))
        for raw in (b'{"brightness":30}', b'{"duration":0}', b'{"duration":86401}'):
            self.assertEqual((await session.dispatch_invoke(invoke(raw), sequence=1)).status, Status.REJECTED)
        self.response = Status.LAUNCHED
        await session.dispatch_invoke(invoke(b'{"duration":600}'), sequence=1)
        self.assertEqual(session.ack.status, Status.LAUNCHED)
        self.assertEqual(self.calls, [('one', 600)])
        self.mesh.observe('room', 'timer', 2, level=10)
        self.assertIsNone(session.observed)
        self.mesh.observe('room', 'timer', 3, duration=600, level=9)
        self.assertEqual(session.observed, (3, 600))

    async def test_decoded_invoke_strict_and_single_use(self):
        session = self.start()
        valid = b'{"brightness":0}'
        invalid = [invoke(raw) for raw in (b'{}', b'!', b'[]', b'null', b'{"duration":1}',
                   b'{"brightness":1,"brightness":2}', b'{"brightness":1,"intent":"x"}',
                   b'{"brightness":false}', b'{"brightness":1.0}', b'{"brightness":"1"}',
                   b'{"brightness":101}', b'{"brightness":-1}', b' '*128 + valid)]
        for message in invalid + [invoke(valid, 42), invoke(valid, params=valid)]:
            self.assertEqual((await session.dispatch_invoke(message, sequence=1)).status, Status.REJECTED)
        self.assertIsNone(session.draft)
        self.assertEqual(self.calls, [])
        for seq, expected in [(1, Status.FULFILLED), (2, Status.REJECTED)]:
            self.assertEqual((await session.dispatch_invoke(invoke(valid), sequence=seq)).status, expected)
        self.assertEqual(self.calls, [('one', 0)])

    async def test_browser_wire_to_owner(self):
        script = '''import {encodeActionInvoke} from './web/display/protocol.js';
          process.stdout.write(encodeActionInvoke({actionId:41,params:{brightness:75},idempotencyKey:91n}));'''
        payload = subprocess.check_output(['node','--input-type=module','-e',script],cwd=SPEC.parents[3])
        session = self.start()
        result = await session.dispatch_invoke(decode_action_invoke(payload), sequence=1)
        self.assertEqual(result.status, Status.FULFILLED)
        self.assertEqual(self.calls, [('one',75)])
        self.assertEqual(session.observed, (1,35))
        self.mesh.observe('room','lights',2,level=75)
        self.assertEqual(session.observed, (2,75))

    async def test_cancel_and_competing_sessions(self):
        cancelled, first, second = self.start(), self.start(), self.start()
        for session in (cancelled, first, second):
            session.preview(42)
        self.assertTrue(cancelled.cancel())
        self.assertIsNone(cancelled.draft)
        self.assertEqual((await cancelled.commit(sequence=1)).status, Status.REJECTED)
        self.assertEqual((await first.commit(sequence=True)).status, Status.REJECTED)
        await first.commit(sequence=1)
        self.assertEqual((await second.commit(sequence=2)).status, Status.REJECTED)
        self.assertEqual(self.calls, [('one', 42)])

    async def test_fences(self):
        for change in (lambda: self.mesh.observe('room', 'lights', 2, level=60),
                       lambda: self.mesh.surface('panel'), lambda: self.mesh.dismiss('panel'),
                       lambda: self.mesh.bind('panel', self.endpoint), lambda: self.link.disconnect(),
                       lambda: self.mesh.owners.update(lights='other'),
                       lambda: setattr(self, 'now', 10), lambda: setattr(self, 'granted', False),
                       lambda: setattr(self, 'admitted', False), lambda: setattr(self, 'permitted', False),
                       lambda: self.owner.release(self.link.seat, self.link.binding)):
            with self.subTest(line=change.__code__.co_firstlineno):
                self.setUp()
                session = self.start()
                session.preview(42)
                change()
                await session.commit(sequence=1)
                self.assertEqual(self.calls, [])

    async def test_lease_expiry_and_wrong_input(self):
        for kwargs in ({'modality': 'keyboard'}, {'revision': True}, {'revision': 2}):
            with self.assertRaises(PermissionError):
                self.start(**kwargs)
        session = self.start(ttl=60)
        session.preview(25)
        self.now = 15
        self.assertEqual(session.state, 'stale')
        self.assertEqual((await session.commit(sequence=1)).status, Status.REJECTED)
        self.assertEqual(self.calls, [])

    async def test_no_fallback_or_parameterless_bypass(self):
        result = await self.link.dispatch_intent(self.version, 41, 'touch', 1)
        self.assertEqual(result.status, Status.REJECTED)
        for seq, response in enumerate((Status.UNAVAILABLE, None), 2):
            self.response = response
            session = self.start()
            session.preview(50)
            await session.commit(sequence=seq)
            self.assertEqual(session.ack.status, response or Status.UNKNOWN)
            self.assertEqual((await session.commit(sequence=seq+1)).status, Status.REJECTED)
        self.assertEqual(self.calls, [('one', 50), ('one', 50)])

    async def test_interrupted_dispatch_is_unknown(self):
        self.response = asyncio.Event()
        session = self.start()
        session.preview(10)
        task = asyncio.create_task(session.commit(sequence=1))
        await asyncio.wait_for(self.response.wait(), 1)
        self.assertFalse(session.cancel())
        self.assertEqual((await session.commit(sequence=2)).status, Status.REJECTED)
        task.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await task
        self.assertEqual(session.state, 'unknown')
        self.assertEqual(session.ack.status, Status.UNKNOWN)
        self.assertEqual(session.observed, (1, 35))
        self.assertEqual(self.calls, [('one', 10)])

    async def test_stalled_provider_hits_session_deadline(self):
        self.response = asyncio.Event()
        session = self.start()
        session.preview(20)
        self.now = 9.99
        result = await asyncio.wait_for(session.commit(sequence=1), 1)
        self.assertEqual(result.status, Status.UNKNOWN)
        self.assertTrue(self.response.is_set())
        self.assertEqual(self.calls, [('one', 20)])
