import unittest
from dataclasses import replace

from controller.mesh_activity import MeshActivities, Endpoint
from controller.mesh_activity_owner import ActivityLink, ActivityOwner, ComposedOwner, Seat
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


class CompositionTest(unittest.TestCase):
    def setUp(self):
        self.now = 0
        self.effects = []
        self.mesh = MeshActivities(SPEC, {'build':'worker'}, clock=lambda:self.now)
        self.mesh.observe('worker','build',1,detail='72%',ttl=90)
        self.grants = set()
        for name, scopes in [('desk',{'text'}), ('tablet',{'text','volume'}),
                             ('dial',{'volume'}), ('panel',set())]:
            caps = {('build',s,'keyboard' if s=='text' else 'encoder') for s in scopes}
            self.mesh.bind(name,Endpoint('panel','shared','home',{'build'},{'build'} if scopes else set(),
                                         {'keyboard','encoder'},occupied=False,capabilities=caps))
            self.grants.update((name,s) for s in scopes)
        self.owner = ComposedOwner('worker','build','instance-1',
            lambda seat,key,scope:(seat.endpoint,scope) in self.grants,
            {s:lambda s=s:self.effects.append(s) is None for s in ('text','volume')},clock=lambda:self.now)

    def attach(self, name, scope, binding=None):
        seat = Seat('local',name)
        link = ActivityLink(self.mesh,seat,self.owner[scope])
        binding = binding or self.owner[scope].acquire(seat,consent=True)
        self.assertTrue(link.attach(binding,consent=True))
        return link

    def view(self,name):
        from controller.appliance_publish import compile_example
        snapshot = self.mesh.surface(name)
        compile_example(snapshot)
        definition = snapshot['definition']
        return definition['version'], {a['key']:a['id'] for a in definition['actions']}

    def test_transfer_text_preserves_dial_and_passive_view(self):
        desk = self.attach('desk','text')
        dial = self.attach('dial','volume')
        dv,d = self.view('desk')
        av,a = self.view('dial')
        self.assertEqual(self.view('panel')[1],{})
        self.assertFalse(self.mesh.claim('panel','build',consent=True))
        text = self.owner['text']
        target = Seat('local','tablet')
        offer = text.prepare(desk.seat,desk.binding,target)
        accepted = text.accept(target,offer,ready=True,consent=True)
        self.assertIsNotNone(accepted)
        tablet = self.attach('tablet','text',accepted)
        self.assertEqual(desk.dispatch(dv,d['build:text'],'keyboard',1),'denied')
        tv,t = self.view('tablet')
        self.assertEqual(tablet.dispatch(tv,t['build:text'],'keyboard',1),'confirmed')
        self.mesh.bind('desk',replace(self.mesh.endpoints['desk'],online=False))
        self.assertEqual(dial.dispatch(av,a['build:volume'],'encoder',1),'confirmed')
        self.assertEqual(self.effects,['text','volume'])

    def test_same_seat_same_term_isolation_and_revocation(self):
        text = self.attach('tablet','text')
        audio = self.attach('tablet','volume')
        v,actions = self.view('tablet')
        t,a = actions['build:text'],actions['build:volume']
        self.assertEqual(audio.authority.commit(audio.seat,text.binding,1),'denied')
        self.assertEqual(audio.dispatch(v,t,'encoder',1),'denied')
        self.assertEqual(audio.dispatch(v,a,'keyboard',1),'denied')
        self.assertEqual(audio.dispatch(v,a,'encoder',1,lambda:True),'denied')
        self.assertEqual(audio.dispatch(v,a,'encoder',1),'confirmed')
        self.assertEqual(text.dispatch(v,t,'keyboard',1),'confirmed')
        self.grants.remove(('tablet','text'))
        self.assertEqual(text.dispatch(v,t,'keyboard',2),'denied')
        v,actions = self.view('tablet')
        self.assertEqual(set(actions),{'build:volume'})
        self.assertEqual(audio.dispatch(v,actions['build:volume'],'encoder',2),'confirmed')
        self.assertEqual(self.effects,['volume','text','volume'])

    def test_expiry_and_replacement(self):
        text = self.attach('desk','text')
        dial = self.attach('dial','volume')
        v,actions = self.view('dial')
        self.now = 10
        self.assertTrue(dial.authority.renew(dial.seat,dial.binding))
        self.now = 16
        self.assertFalse(text.reconcile())
        self.assertEqual(dial.dispatch(v,actions['build:volume'],'encoder',1),'confirmed')
        self.mesh.observe('worker','build',2,replaced=True)
        self.assertEqual(dial.dispatch(v,actions['build:volume'],'encoder',2),'denied')
        self.assertEqual(self.view('dial')[1],{})
