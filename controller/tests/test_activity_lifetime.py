from dataclasses import replace
import unittest

from controller.appliance_publish import Publications, compile_example
from controller.appliance_timer_access import TimerAccess
from controller.display_protocol import action_pb2, encode_frame
from controller.intent_fulfillment import Result, Status
from controller.media_publication import AdjustmentStep, ComposedAdjustment, IntentRegistrations
from controller.tests.test_mesh_manipulation import AdjustmentFixture


class ActivityLifetime(AdjustmentFixture, unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.setup_adjustments()
        self.epochs = dict(lights=1, timer=1, lighting=1)
        self.refuse = set()
        self.conflict = set()
        self.steps = []
        for number, (key, target) in enumerate(zip(self.epochs, (80, 600, 15)), 41):
            scope = 'duration' if key == 'timer' else 'brightness'
            self.setup_link(key, scope, number=number, combined='three')

            async def read(key=key):
                self.observe(key, self.calls[-1][1] + int(key in self.conflict))

            self.steps.append(AdjustmentStep(self.link, target, read, required=key != 'timer',
                                             grant_revision=lambda key=key: self.epochs[key]))

    def observe(self, key, value, **kwargs):
        field = 'duration' if key == 'timer' else 'level'
        self.mesh.observe('room', key, self.mesh.activities[key].revision + 1, **{field: value}, **kwargs)

    async def handle(self, item, value):
        self.calls.append((item.subject, value))
        return Result(Status.REJECTED if item.subject in self.refuse else Status.FULFILLED, 'fixture')

    def review(self):
        return ComposedAdjustment('Study', self.steps, modality='touch')

    async def apply(self, binding, *, frame=None, current=lambda: True):
        snap = binding.snapshot()
        if frame is None:
            frame, _ = compile_example(snap)
        event = action_pb2.InteractionEvent(node_id=1, target_id=snap['definition']['id'],
            action=action_pb2.ActionInvoke(action_id=1, idempotency_key=42))
        return await binding.dispatch(frame, encode_frame('interaction_event', event), current)

    async def test_optional_refusal_and_explicit_one_shot_restoration(self):
        access = TimerAccess(':memory:', lambda: self.now)
        self.addCleanup(access.db.close)
        token, code = access.pair()
        access.grant(code, 'remote', 60)
        digest = access.digest(token)
        pubs, registry = Publications(access), IntentRegistrations()
        self.refuse.add('timer')
        first = self.review()
        self.assertEqual(first.state, 'review')
        self.assertIn('Optional', str(first.snapshot()))
        self.assertIn('Required', str(first.snapshot()))

        async def publish(binding, receipt):
            pubs.change('publish', binding.snapshot(), seconds=15)
            generation, frame, data = pubs.current(digest)
            registry.register(digest, generation, binding)
            current = lambda: registry(digest, generation) is binding
            self.assertEqual(await self.apply(binding, frame=frame, current=current), receipt)
            self.assertEqual(await self.apply(binding), 'denied')
            self.assertTrue(await registry.refresh(pubs, (digest, generation, frame, data), binding, receipt, current))
            self.assertIsNone(registry(digest, generation + 1))
            self.assertFalse(binding.report()['definition']['actions'])

        await publish(first, 'unknown')
        self.assertEqual(first.state, 'active')
        self.assertIn('Declined', str(first.report()))
        restore = first.end(propose_restoration=True)
        self.assertEqual(first.state, 'ended')
        self.assertIsNone(first.end(propose_restoration=True))
        self.assertEqual(self.calls, [('lights', 80), ('timer', 600), ('lighting', 15)])
        self.assertNotEqual(first.snapshot()['definition']['id'], restore.snapshot()['definition']['id'])
        self.assertIn('Restore', str(restore.snapshot()))
        self.assertNotIn('Timer', str(restore.snapshot()))
        await publish(restore, 'confirmed')
        self.assertEqual(self.calls[3:], [('lights', 35), ('lighting', 35)])
        self.assertEqual(restore.state, 'ended')
        self.assertIsNone(restore.end(propose_restoration=True))

    async def test_required_failure_stops_and_restore_refusal_is_final(self):
        self.steps[1] = replace(self.steps[1], required=True)
        self.refuse.add('timer')
        binding = self.review()
        self.assertEqual(await self.apply(binding), 'unknown')
        self.assertEqual(binding.state, 'stopped')
        self.assertIn('Earlier step stopped', str(binding.report()))
        restore = binding.end(propose_restoration=True)
        self.refuse.add('lights')
        self.assertEqual(await self.apply(restore), 'denied')
        self.assertIn('Declined', str(restore.report()))
        self.assertEqual(await self.apply(restore), 'denied')
        self.assertIsNone(restore.end(propose_restoration=True))
        self.assertEqual(self.calls, [('lights', 80), ('timer', 600), ('lights', 35)])

    async def test_optional_unavailable_stays_skipped_even_if_provider_returns(self):
        op = self.steps[1].link.authority.operation
        permitted = op.permitted
        op.permitted = lambda *_: False
        binding = self.review()
        op.permitted = permitted
        self.assertEqual(await self.apply(binding), 'unknown')
        self.assertIn('No eligible provider', str(binding.report()))
        self.assertEqual(self.calls, [('lights', 80), ('lighting', 15)])
        self.assertIsNone(binding.end())
        self.assertIsNone(binding.end(propose_restoration=True))

    async def test_same_value_new_revision_and_grant_turnover_exclude_effects(self):
        binding = self.review()
        self.assertEqual(await self.apply(binding), 'confirmed')
        self.observe('lights', 50)
        self.observe('lights', 80)
        self.epochs['timer'] += 1
        restore = binding.end(propose_restoration=True)
        self.assertEqual(await self.apply(restore), 'confirmed')
        self.assertEqual(self.calls[3:], [('lighting', 35)])

    async def test_incarnation_owner_and_sequence_changes_exclude_effects(self):
        binding = self.review()
        self.assertEqual(await self.apply(binding), 'confirmed')
        self.observe('lights', 80, replaced=True)
        self.steps[1].link.authority.instance = 'replacement'
        self.steps[2].link.authority.sequence += 1
        self.assertIsNone(binding.end(propose_restoration=True))

    async def test_new_lease_and_narrower_provider_grant_do_not_inherit_effects(self):
        permitted = {'one', 'two'}
        self.steps[1].link.authority.operation.permitted = lambda _, d: d.provider in permitted
        binding = self.review()
        self.assertEqual(await self.apply(binding), 'confirmed')
        link = self.steps[0].link
        self.assertTrue(link.authority.release(link.seat, link.binding))
        self.assertFalse(link.reconcile())
        self.assertTrue(link.attach(link.authority.acquire(link.seat, consent=True), consent=True))
        permitted.remove('two')
        restore = binding.end(propose_restoration=True)
        self.assertEqual(await self.apply(restore), 'confirmed')
        self.assertEqual(self.calls[3:], [('lighting', 35)])

    async def test_noops_conflicts_and_unversioned_grants_are_never_restored(self):
        self.steps[0] = replace(self.steps[0], target=35)
        self.conflict.add('timer')
        self.steps[2] = replace(self.steps[2], grant_revision=None)
        binding = self.review()
        self.assertEqual(await self.apply(binding), 'unknown')
        self.assertIsNone(binding.end(propose_restoration=True))

    async def test_after_review_new_observation_blocks_before_first_inverse(self):
        binding = self.review()
        await self.apply(binding)
        restore = binding.end(propose_restoration=True)
        self.observe('lighting', 15)
        self.assertEqual(await self.apply(restore), 'denied')
        self.assertIn('Observation changed', str(restore.report()))
        self.assertEqual(len(self.calls), 3)

    async def test_during_restore_grant_change_stops_next_inverse(self):
        original = self.steps[0].read_owner

        async def read():
            await original()
            if self.calls[-1][1] == 35:
                self.assertEqual(restore.state, 'applying')
                self.epochs['timer'] += 1

        self.steps[0] = replace(self.steps[0], read_owner=read)
        binding = self.review()
        await self.apply(binding)
        restore = binding.end(propose_restoration=True)
        self.assertEqual(await self.apply(restore), 'unknown')
        self.assertIn('Grant changed', str(restore.report()))
        self.assertEqual(self.calls[3:], [('lights', 35)])

    async def test_expiry_and_early_end(self):
        binding = self.review()
        self.assertIsNone(binding.end(propose_restoration=True))
        self.assertEqual(await self.apply(binding), 'denied')
        binding = self.review()
        await self.apply(binding)
        self.now = 16
        self.assertIsNone(binding.end(propose_restoration=True))
