import unittest
from dataclasses import replace
from controller.mesh_activity import CapabilityClaim, Endpoint, MeshActivities
from controller.tests.test_mesh_hci import SPEC


class MeshActivityTests(unittest.TestCase):
    def setUp(self):
        self.now = 10
        self.mesh = MeshActivities(SPEC, {'build':'worker','review':'editor'},clock=lambda:self.now)
        keys = frozenset(['build','review'])
        self.panel = Endpoint('panel','shared','ambient',keys,keys,{'touch'},keys,False)
        self.desk = Endpoint('desktop','solo','home',keys,keys,{'keyboard','switch'},keys,False)
        self.mesh.bind('panel',self.panel)
        self.mesh.bind('desk',self.desk)
        self.mesh.observe('worker','build',1,detail='72%')
        self.mesh.observe('editor','review',1,detail='private file')

    def hints(self, name='desk', **options):
        definition = self.mesh.surface(name, **options)['definition']
        ir = definition['meta']['ozma_ir']
        return ir.get('composition', ir)['activities']

    def test_identity_follows_activity_across_views_and_control_transfer(self):
        m = self.mesh
        first = self.hints()
        identity = first['build.label']['id']
        self.assertRegex(identity, r'^[0-9a-f]{32}$')
        self.assertNotEqual(identity, first['review.label']['id'])
        viewing = {'id':identity, 'mode':'view'}
        controlling = {'id':identity, 'mode':'control'}
        self.assertEqual(first['build.label'], viewing)
        self.assertEqual(self.hints('panel', invoked=True), {'build.label':viewing})
        self.assertTrue(m.claim('desk','build',consent=True))
        m.observe('worker','build',2,detail='90%')
        self.assertEqual(self.hints()['build.label'], controlling)
        self.assertIsNone(m.resolve('desk',m.generation,identity,'keyboard'))
        offer = m.prepare('desk','panel','build')
        self.assertTrue(m.accept('panel',offer,ready=True,consent=True))
        self.assertEqual(self.hints('panel', invoked=True)['build.label'], controlling)
        self.assertEqual(self.hints()['build.label'], viewing)
        m.dismiss('panel')
        self.assertEqual(self.hints('panel', invoked=True)['build.label'], viewing)

    def test_identity_rotates_on_lifetime_and_privacy_boundaries(self):
        m = self.mesh
        def identity():
            return self.hints()['build.label']['id']
        ids = [identity()]
        self.assertTrue(m.claim('desk','build',consent=True))
        old = m.surface('desk')['definition']['version']
        m.observe('worker','build',2,replaced=True)
        self.assertIsNone(m.resolve('desk',old,1,'keyboard'))
        self.assertEqual(self.hints()['build.label']['mode'], 'view')
        ids.append(identity())
        m.observe('worker','build',3,private=True)
        self.assertIsNone(m.surface('panel',invoked=True))
        ids.append(identity())
        m.observe('worker','build',4,ttl=1)
        ids.append(identity())
        self.now += 1
        self.assertNotIn('build.label', self.hints())
        m.observe('worker','build',5)
        ids.append(identity())
        m.observe('worker','build',6,ended=True)
        m.observe('worker','build',7)
        ids.append(identity())
        self.assertEqual(len(set(ids)), len(ids))

    def test_scoped_control_rebind_and_attention_filter_identity(self):
        m = self.mesh
        identity = self.hints()['build.label']['id']
        self.assertNotIn(identity, str(m.surface('panel')))
        m.bind('desk',replace(self.desk,capabilities={('build','cancel','keyboard')}))
        self.assertTrue(m.claim('desk','build',consent=True,scope='cancel',
                                claim_token=CapabilityClaim(object(),1)))
        view = m.surface('desk')['definition']
        hints = view['meta']['ozma_ir']['composition']['activities']
        self.assertEqual(hints['build.label'], {'id':identity,'mode':'control'})
        m.bind('desk',replace(self.desk,audience='guest',control=set(),visibility='quiet'))
        self.assertIsNone(m.resolve('desk',view['version'],view['actions'][0]['id'],'keyboard',scope='cancel'))
        self.assertIsNone(m.surface('desk'))
        self.assertEqual(self.hints(invoked=True), {'build.label':{'id':identity,'mode':'view'}})
        m.bind('desk',replace(self.desk,occupied=None,read={'review'},control=set()))
        self.assertIsNone(m.surface('desk'))
        self.assertNotIn(identity, str(m.surface('desk',invoked=True)))

    def test_move_control_keep_process(self):
        m=self.mesh
        self.assertTrue(m.claim('desk','build',consent=True))
        self.assertFalse(m.claim('panel','build',consent=True))
        source=m.surface('desk')['definition']['version']
        offer=m.prepare('desk','panel','build')
        self.assertIsNotNone(offer)
        m.observe('worker','build',2,detail='89%')
        self.assertEqual(m.resolve('desk',source,1,'keyboard'),('worker','build'))
        self.assertFalse(m.accept('panel',offer,ready=False,consent=True))
        self.assertFalse(m.accept('panel',offer,ready=True,consent=True))
        self.assertEqual(m.resolve('desk',source,1,'switch'),('worker','build'))
        offer=m.prepare('desk','panel','build')
        self.assertTrue(m.accept('panel',offer,ready=True,consent=True))
        self.assertIsNone(m.resolve('desk',source,1,'keyboard'))
        passive=m.surface('panel')
        self.assertNotIn('private file',str(passive))
        self.assertIsNone(m.resolve('panel',m.generation,1,'touch'))
        view=m.surface('panel',invoked=True)
        self.assertEqual(view['values']['build.detail'],'89%')
        self.assertIsNone(m.resolve('panel',m.generation,1,'keyboard'))
        self.assertEqual(m.resolve('panel',m.generation,1,'touch'),('worker','build'))
        m.bind('panel',replace(self.panel,online=False))
        self.assertIsNone(m.surface('panel',invoked=True))
        self.assertEqual(m.activities['build'].owner,'worker')
        self.assertIsNone(m.activities['build'].holder)

    def test_expiry_revoke_and_owner(self):
        m=self.mesh
        with self.assertRaises(PermissionError): m.observe('editor','build',2)
        self.assertFalse(m.claim('panel','review',consent=True))
        self.assertFalse(m.claim('desk','build',consent=1))
        m.claim('desk','build',consent=True)
        offer=m.prepare('desk','panel','build')
        self.now+=11
        self.assertFalse(m.accept('panel',offer,ready=True,consent=True))
        offer=m.prepare('desk','panel','build')
        m.bind('panel',replace(self.panel,control=frozenset()))
        self.assertFalse(m.accept('panel',offer,ready=True,consent=True))
        self.now+=20
        self.assertIsNone(m.surface('desk'))
        with self.assertRaises(ValueError): m.observe('worker','build',1)

    def test_attention_no_interruption_or_automatic_replay(self):
        m=self.mesh
        m.bind('desk',replace(self.desk,occupied=True))
        self.assertIsNone(m.surface('desk'))
        def route(token,key='build'):
            return m.route(token,key,['desk','panel'],deadline=20)
        self.assertIsNone(route('private','review'))
        self.assertEqual(route('complete'),'panel')
        m.bind('desk',self.desk)
        self.assertIsNone(route('complete'))
        m.bind('desk',replace(self.desk,visibility='quiet'))
        m.bind('panel',replace(self.panel,occupied=None))
        self.assertIsNone(route('later'))
        self.now=21
        m.bind('desk',self.desk)
        self.assertIsNone(route('later'))

    def test_private_transition_invalidates_control(self):
        m=self.mesh
        m.claim('panel','build',consent=True)
        m.surface('panel',invoked=True)
        old=m.generation
        m.observe('worker','build',2,private=True)
        self.assertIsNone(m.resolve('panel',old,1,'touch'))
        self.assertIsNone(m.surface('panel'))
        m.observe('worker','build',3,ended=True)
        self.assertNotIn('build',m.activities)

    def test_reopen_fences_old_view_and_sibling_read_is_independent(self):
        m=self.mesh
        m.claim('desk','build',consent=True)
        version=m.surface('desk')['definition']['version']
        self.assertEqual(m.surface('panel')['definition']['actions'],[])
        self.assertEqual(m.resolve('desk',version,1,'keyboard'),('worker','build'))
        m.dismiss('desk')
        self.assertIsNone(m.resolve('desk',version,1,'keyboard'))
        self.assertTrue(m.claim('desk','build',consent=True))
        current=m.surface('desk')['definition']['version']
        self.assertIsNone(m.resolve('desk',version,1,'keyboard'))
        self.assertEqual(m.resolve('desk',current,1,'keyboard'),('worker','build'))
