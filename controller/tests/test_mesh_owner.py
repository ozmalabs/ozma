import unittest
from dataclasses import replace

from controller.mesh_activity import MeshActivities, Endpoint
from controller.mesh_activity_owner import ActivityLink, ActivityOwner, Seat
from controller.tests.test_mesh_hci import SPEC


class PeerTest(unittest.TestCase):
    def setUp(self):
        self.now = 0
        self.a = Seat('west', 'desktop')
        self.b = Seat('east', 'panel')
        self.grants = {self.a,self.b}
        self.owner = self.new_owner('build-1')
        self.left = self.link(self.a, 'keyboard')
        self.right = self.link(self.b, 'touch')
        self.first = self.owner.acquire(self.a,consent=True)
        self.assertTrue(self.left.attach(self.first,consent=True))
        self.version = self.show(self.left)
        self.effects = []

    def new_owner(self, instance):
        return ActivityOwner('worker','build',instance,
                             lambda seat,key: seat in self.grants and key=='build',clock=lambda:self.now)

    def link(self,seat,modality):
        mesh=MeshActivities(SPEC,{'build':'worker'},clock=lambda:self.now)
        mesh.bind(seat.endpoint, Endpoint(seat.endpoint,'shared','home',{'build'},{'build'},{modality},occupied=False))
        mesh.observe('worker','build',1,detail='Building',ttl=120)
        return ActivityLink(mesh,seat,self.owner)

    def show(self, link):
        return link.mesh.surface(link.seat.endpoint)['definition']['version']

    def effect(self):
        self.effects.append(self.now)
        return True

    def test_transfer_fences_queued_input_before_source_receives_update(self):
        self.assertEqual(self.left.dispatch(self.version,1,'keyboard',1,self.effect),'confirmed')
        queued = lambda: self.owner.commit(self.a,self.first,2,self.effect)
        offer=self.owner.prepare(self.a,self.first,self.b)
        self.assertIsNone(self.owner.prepare(self.a,self.first,self.b))
        self.assertIsNone(self.owner.accept(self.a,offer,ready=True,consent=True))
        second=self.owner.accept(self.b,offer,ready=True,consent=True)
        self.assertTrue(self.right.attach(second,consent=True))
        self.assertTrue(self.right.attach(second,consent=True))
        self.assertEqual(queued(),'denied')
        self.assertEqual(self.left.dispatch(self.version,1,'keyboard',3,self.effect),'denied')
        self.assertFalse(self.left.mesh.held_by('build','desktop'))
        v=self.show(self.right)
        self.assertEqual(self.right.dispatch(v,1,'keyboard',1,self.effect),'denied')
        self.assertEqual(self.right.dispatch(v,1,'touch',1,self.effect),'confirmed')
        self.assertEqual(self.right.dispatch(v,1,'touch',1,self.effect),'denied')
        self.assertEqual(len(self.effects),2)

    def test_partition_local_observation_and_explicit_reacquisition(self):
        self.left.disconnect()
        self.assertEqual(self.left.mesh.surface('desktop')['definition']['actions'],[])
        self.assertEqual(self.left.dispatch(self.version,1,'keyboard',1,self.effect),'denied')
        self.now=14
        self.left.connected=True
        self.assertFalse(self.left.attach(self.first,consent=True))
        self.assertIsNone(self.owner.acquire(self.b,consent=True))
        self.now=15
        self.assertFalse(self.owner.renew(self.a,self.first))
        self.assertIsNone(self.owner.acquire(self.b,consent=False))
        second=self.owner.acquire(self.b,consent=True)
        self.assertTrue(self.right.attach(second,consent=True))
        self.left.connected=True
        self.assertFalse(self.left.attach(self.first,consent=True))
        self.assertEqual(self.effects,[])

    def test_decline_and_timeout_preserve_source(self):
        offer=self.owner.prepare(self.a,self.first,self.b)
        self.assertIsNone(self.owner.accept(self.b,offer,ready=False,consent=True))
        self.assertIsNone(self.owner.accept(self.b,offer,ready=True,consent=True))
        offer=self.owner.prepare(self.a,self.first,self.b)
        self.now=10
        self.assertIsNone(self.owner.accept(self.b,offer,ready=True,consent=True))
        self.assertTrue(self.owner.renew(self.a,self.first))
        self.now=19
        self.assertEqual(self.owner.current(),self.first)
        self.grants.remove(self.a)
        self.assertEqual(self.left.dispatch(self.version,1,'keyboard',1,self.effect),'denied')
        self.assertIsNone(self.owner.current())

    def test_restart_and_unknown_effect_do_not_replay(self):
        def uncertain():
            self.effect()
            raise TimeoutError()
        self.assertEqual(self.owner.commit(self.a,self.first,1,uncertain),'unknown')
        self.assertEqual(self.owner.commit(self.a,self.first,1,self.effect),'denied')
        restarted=self.new_owner('build-2')
        fresh=restarted.acquire(self.a,consent=True)
        self.assertEqual(fresh.term,self.first.term)
        self.assertEqual(restarted.commit(self.a,self.first,2,self.effect),'denied')
        self.assertFalse(restarted.release(self.b,fresh))
        self.assertTrue(restarted.release(self.a,fresh))
        self.assertEqual(len(self.effects),1)

    def test_target_permission_loss(self):
        offer=self.owner.prepare(self.a,self.first,self.b)
        self.grants.remove(self.b)
        self.assertIsNone(self.owner.accept(self.b,offer,ready=True,consent=True))
        self.assertEqual(self.owner.current(),self.first)
        self.grants.add(self.b)
        offer=self.owner.prepare(self.a,self.first,self.b)
        self.right.mesh.bind('panel',replace(self.right.mesh.endpoints['panel'],control=frozenset()))
        second=self.owner.accept(self.b,offer,ready=True,consent=True)
        self.assertFalse(self.right.attach(second,consent=True))
        self.assertIsNone(self.owner.current())

    def test_late_disconnect_cannot_release_replacement_link(self):
        mesh = self.left.mesh
        mesh.dismiss('desktop')
        self.assertTrue(self.owner.release(self.a, self.first))
        fresh = self.owner.acquire(self.a, consent=True)
        replacement = ActivityLink(mesh, self.a, self.owner)
        self.assertTrue(replacement.attach(fresh, consent=True))
        version = self.show(replacement)
        mesh.observe('worker','build',2,detail='Linking')
        self.left.disconnect()
        self.assertEqual(replacement.dispatch(version,1,'keyboard',1,self.effect),'confirmed')
        self.assertEqual(replacement.dispatch(self.version,1,'keyboard',2,self.effect),'denied')
