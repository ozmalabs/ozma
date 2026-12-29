import unittest
from dataclasses import replace

from controller.mesh_activity import Endpoint, MeshActivities
from controller.activity_review import ParticipationReview
from controller.mesh_activity_owner import ActivityLink, ParticipatingOwner, Seat
from controller.tests.test_mesh_hci import SPEC


class ParticipationTest(unittest.TestCase):
    def setUp(self):
        self.now = 0
        self.a, self.b = Seat('west', 'desktop'), Seat('east', 'panel')
        self.members = {self.a, self.b}
        self.controllers = {self.a, self.b}
        self.moves = []
        self.effect = lambda: True
        self.owner = ParticipatingOwner('worker', 'build', 'run1',
            lambda seat, key: seat in self.controllers, participate=lambda seat, key: seat in self.members,
            destination='Workshop', can_move=lambda seat, key, label: label in ('Workshop', 'Studio'),
            move=self.move, clock=lambda: self.now)
        self.left, self.right = self.link(self.a), self.link(self.b)

    def move(self, destination):
        self.moves.append(destination)
        return self.effect()

    def link(self, seat):
        mesh = MeshActivities(SPEC, {'build': 'worker'}, clock=lambda: self.now)
        mesh.bind(seat.endpoint, Endpoint(seat.endpoint, 'shared', 'home', {'build'}, {'build'}, {'touch'}, occupied=False))
        mesh.observe('worker', 'build', 1, ttl=120)
        return ActivityLink(mesh, seat, self.owner)

    def show(self, link):
        view = link.mesh.surface(link.seat.endpoint)['definition']
        ir = view['meta']['ozma_ir']
        return view['version'], ir.get('composition', ir)['activities']['build.label']

    def start(self):
        self.assertTrue(self.left.join(consent=True))
        self.assertTrue(self.right.join(consent=True))
        binding = self.owner.acquire(self.a, consent=True)
        self.assertTrue(self.left.attach(binding, consent=True))
        return binding

    def test_participation_is_separate_from_read_and_control(self):
        self.assertNotIn('destination', self.show(self.left)[1])
        self.assertIsNone(self.owner.acquire(self.a, consent=True))
        self.assertFalse(self.left.join(consent=1))
        self.members.remove(self.b)
        self.assertFalse(self.right.join(consent=True))
        self.controllers.remove(self.a)
        self.assertTrue(self.left.join(consent=True))
        self.assertIsNone(self.owner.acquire(self.a, consent=True))
        self.assertFalse(self.left.mesh.claim('desktop', 'build', consent=True))
        _, hint = self.show(self.left)
        self.assertEqual((hint['role'], hint['mode'], hint['destination']), ('participant', 'view', 'Workshop'))
        self.assertTrue(self.left.leave())
        self.assertNotIn('role', self.show(self.left)[1])
        self.assertFalse(self.left.leave())

    def test_host_review_never_reuses_choices_or_follows_a_replacement(self):
        def review():
            return ParticipationReview(self.left, self.left.mesh.surface('desktop'), current=lambda: True)
        initial = review()
        token = initial.controls()[0]['choice']
        fresh = review()
        self.assertEqual(initial.submit(token), 'denied')
        self.assertEqual(fresh.submit(token), 'denied')
        choice = fresh.controls()[0]['choice']
        self.assertEqual(fresh.submit(choice), 'confirmed')
        self.assertEqual(fresh.submit(choice), 'denied')
        self.assertIsNone(self.owner.current())
        leaving = review()
        token = leaving.controls()[0]['choice']
        self.left.mesh.observe('worker','build',2,replaced=True)
        self.assertEqual(leaving.submit(token),'denied')
        self.assertFalse(self.moves)

    def test_host_review_rechecks_lease_after_preparation(self):
        self.start()
        current = True
        def prepare(label):
            nonlocal current
            current = False
            return True
        review = ParticipationReview(self.left,self.left.mesh.surface('desktop'),current=lambda:current,
                                     destinations=['Other','Workshop','Studio'],ready=prepare)
        self.assertEqual([row['label'] for row in review.controls()],['Leave activity','Move execution to Studio'])
        self.assertEqual(review.submit(review.controls()[1]['choice']), 'denied')
        self.assertFalse(self.moves)

    def test_transfer_then_separate_execution_move(self):
        first = self.start()
        version, hint = self.show(self.left)
        self.assertEqual(hint['role'], 'controller')
        offer = self.owner.prepare(self.a, first, self.b)
        second = self.owner.accept(self.b, offer, ready=True, consent=True)
        self.assertTrue(self.right.attach(second, consent=True))
        self.assertEqual(self.left.move_execution(version, 1, 'Studio', ready=True, consent=True), 'denied')
        self.assertEqual(self.show(self.left)[1]['role'], 'participant')
        version, hint = self.show(self.right)
        self.assertEqual((hint['role'], hint['destination']), ('controller', 'Workshop'))
        for label, ready, consent in [('Studio', False, True), ('Studio', True, False), ('Other', True, True)]:
            self.assertEqual(self.right.move_execution(version, 1, label, ready=ready, consent=consent), 'denied')
        self.assertEqual(self.moves, [])
        self.assertEqual(self.right.move_execution(version, 1, 'Studio', ready=True, consent=True), 'confirmed')
        self.assertEqual(self.owner.current(), second)
        self.assertEqual(self.show(self.left)[1]['destination'], 'Studio')
        self.assertEqual(self.moves, ['Studio'])
        self.assertTrue(self.right.leave())
        self.assertIsNone(self.owner.current())
        self.assertEqual(self.owner.destination, 'Studio')

    def test_partition_during_commit_lost_ack_reconnect(self):
        first = self.start()
        version, _ = self.show(self.left)

        def interrupt():
            self.left.disconnect()
            raise TimeoutError()

        self.effect = interrupt
        self.assertEqual(self.left.move_execution(version, 7, 'Studio', ready=True, consent=True), 'unknown')
        self.assertIsNone(self.show(self.right)[1]['destination'])
        self.assertIsNone(self.owner.acquire(self.b, consent=True))
        self.left.connected = True
        self.assertNotIn('destination', self.show(self.left)[1])
        self.assertTrue(self.left.join(consent=True))
        self.assertFalse(self.left.attach(first, consent=True))
        self.assertFalse(self.owner.renew(self.a, first))
        self.now = 16
        fresh = self.owner.acquire(self.b, consent=True)
        self.assertTrue(self.right.attach(fresh, consent=True))
        v, _ = self.show(self.right)
        self.assertEqual(self.right.move_execution(v, 1, 'Studio', ready=True, consent=True), 'denied')
        self.owner.observe_destination('Studio')
        self.assertEqual(self.owner.move_execution(self.a, first, 8, 'Workshop', ready=True, consent=True), 'denied')
        self.assertEqual(self.left.move_execution(version, 7, 'Studio', ready=True, consent=True), 'denied')
        self.assertEqual(self.moves, ['Studio'])
        self.assertEqual(self.show(self.right)[1]['destination'], 'Studio')

    def test_control_commit_interrupted_after_effect(self):
        first = self.start()
        version, _ = self.show(self.left)
        effects = []

        def interrupt():
            effects.append('applied')
            self.left.disconnect()
            raise TimeoutError()

        self.assertEqual(self.left.dispatch(version, 1, 'touch', 1, interrupt), 'unknown')
        self.assertIsNone(self.owner.acquire(self.b, consent=True))
        replacement = ActivityLink(self.left.mesh, self.a, self.owner)
        self.assertTrue(replacement.join(consent=True))
        self.assertFalse(replacement.attach(first, consent=True))
        self.assertEqual(self.owner.commit(self.a, first, 2, interrupt), 'denied')
        self.now = 16
        fresh = self.owner.acquire(self.a, consent=True)
        self.assertTrue(replacement.attach(fresh, consent=True))
        self.assertEqual(replacement.dispatch(version, 1, 'touch', 1, interrupt), 'denied')
        self.assertEqual(effects, ['applied'])
        self.assertEqual(self.moves, [])

    def test_rejection_and_lost_reply_consume_sequence(self):
        first = self.start()
        self.effect = lambda: False
        self.assertEqual(self.owner.move_execution(self.a, first, 2, 'Studio', ready=True, consent=True), 'rejected')
        self.assertEqual(self.owner.destination, 'Workshop')
        self.effect = lambda: None
        self.assertEqual(self.owner.move_execution(self.a, first, 3, 'Studio', ready=True, consent=True), 'unknown')
        self.owner.observe_destination('Workshop')
        self.assertEqual(self.owner.move_execution(self.a, first, 3, 'Studio', ready=True, consent=True), 'denied')
        self.assertEqual(self.moves, ['Studio', 'Studio'])

    def test_target_leaves_before_accept_and_source_revoked(self):
        first = self.start()
        offer = self.owner.prepare(self.a, first, self.b)
        self.right.leave()
        self.right.join(consent=True)
        self.assertIsNone(self.owner.accept(self.b, offer, ready=True, consent=True))
        self.members.remove(self.a)
        self.assertNotIn('role', self.show(self.left)[1])
        self.assertIsNone(self.owner.current())

    def test_rebind_replacement_expiry_and_dismiss_clear_participation(self):
        for change in ('bind', 'replace', 'expire', 'dismiss'):
            with self.subTest(change=change):
                self.setUp()
                self.start()
                mesh = self.left.mesh
                if change == 'bind':
                    mesh.bind('desktop', replace(mesh.endpoints['desktop'], read=set(), control=set()))
                elif change == 'replace':
                    mesh.observe('worker', 'build', 2, replaced=True)
                elif change == 'expire':
                    self.now = 121
                else:
                    mesh.dismiss('desktop')
                self.assertNotIn('Workshop', str(mesh.surface('desktop')))
                self.assertFalse(self.left.joined())
                self.assertIsNone(self.owner.current())
