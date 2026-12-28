"""Exercise authored motion, endpoint vetoes and continuity without any device."""
from dataclasses import replace
import json
import subprocess
import unittest

from controller.appliance_publish import compile_example
from controller.mesh_activity import Endpoint, MeshActivities
from controller.mesh_activity_owner import ActivityLink, ComposedOwner, Seat
from controller.mesh_hci import appearance_from_vibe, composition_from_vibe, interaction_from_vibe, motif_from_vibe
from controller.tests.test_mesh_hci import ROOT, SPEC
from controller.tv_home import build_tv_home


class Presentation(unittest.TestCase):
    def test_artwork_vectors(self):
        vectors = json.loads((ROOT/'tests/fixtures/display_ir/activity_art.json').read_text())
        js = '''import {motifFromVibe} from './web/display/mesh-hci.js';
            import {readFileSync} from 'node:fs';
            const cases=JSON.parse(readFileSync(0,'utf8'));
            console.log(JSON.stringify(cases.map(v=>motifFromVibe(v.keywords))));'''
        browser = json.loads(subprocess.check_output(['node','--input-type=module','-e',js],
            cwd=ROOT,input=json.dumps(vectors),text=True))
        for vector,actual in zip(vectors,browser,strict=True):
            self.assertEqual(actual,vector['expected'])
            self.assertEqual(motif_from_vibe(vector['keywords']),actual)

    def test_only_bound_visible_actions_get_art(self):
        args = dict(action_ids={'stock':1,'film':87,'music':33,'timer':6,'lights':10},
                    live={'music':{'available':False},'lights':{'private':True},
                          'timer':{'label':'Film','vibe':{'keywords':['motif:cinema']}}})
        for audience in ('solo','shared','guest'):
            snapshot = build_tv_home('mixed',audience=audience,**args)
            compile_example(snapshot)
            doc = snapshot['definition']
            expected = {'6':'time'}
            if audience=='solo':
                expected.update({'87':'cinema','10':'lighting'})
            self.assertEqual(doc['meta']['ozma_ir']['composition']['motifs'],expected)
            self.assertEqual({a['id'] for a in doc['actions']},{1,*map(int,expected)})
        for options in ({'composition':'grid'},{'visibility':'ambient'},{'allow_feature':False},{'artwork':False}):
            self.assertNotIn('motifs',str(build_tv_home('mixed',**options,**args)))

    def test_composition_vectors(self):
        vectors = json.loads((ROOT/'tests/fixtures/display_ir/interaction_composition.json').read_text())
        js = '''import {compositionFromVibe} from './web/display/mesh-hci.js';
            import {readFileSync} from 'node:fs';
            const cases=JSON.parse(readFileSync(0,'utf8'));
            console.log(JSON.stringify(cases.map(v=>compositionFromVibe(v.keywords))));'''
        browser = json.loads(subprocess.check_output(['node','--input-type=module','-e',js],
            cwd=ROOT,input=json.dumps(vectors),text=True))
        for vector, actual in zip(vectors,browser,strict=True):
            self.assertEqual(actual,vector['expected'])
            self.assertEqual(composition_from_vibe(vector['keywords']),actual)

    def test_feature_veto_and_privacy(self):
        args = dict(action_ids={'stock':1,'hdmi':2,'film':3}, audience='shared',
                    start='film',live={'film':{'detail':'private-title'}})
        feature = build_tv_home('mixed',**args)
        grid = build_tv_home('mixed',composition='grid',**args)
        self.assertEqual(grid,build_tv_home('mixed',allow_feature=False,composition='feature',**args))
        self.assertNotIn('private-title',str(feature))
        for snapshot,mode in [(feature,'feature'),(grid,'grid')]:
            compile_example(snapshot)
            self.assertEqual(snapshot['definition']['meta']['ozma_ir'].pop('composition')['mode'],mode)
        self.assertEqual(feature,grid)
        ambient = build_tv_home('mixed',visibility='ambient',**args)
        self.assertNotIn('composition',ambient['definition']['meta']['ozma_ir'])

    def test_appearance_vectors(self):
        vectors = json.loads((ROOT/'tests/fixtures/display_ir/interaction_appearance.json').read_text())
        js = '''import {appearanceFromVibe} from './web/display/interaction-appearance.js';
            import {readFileSync} from 'node:fs';
            const cases=JSON.parse(readFileSync(0,'utf8'));
            console.log(JSON.stringify(cases.map(v=>appearanceFromVibe(v.vibe))));'''
        browser = json.loads(subprocess.check_output(['node','--input-type=module','-e',js],
            cwd=ROOT,input=json.dumps(vectors),text=True))
        for vector, actual in zip(vectors,browser,strict=True):
            with self.subTest(vector=vector):
                self.assertEqual(actual,vector['expected'])
                self.assertEqual(appearance_from_vibe(vector['vibe']),actual)

    def test_appearance_choice_keeps_motion_and_authority(self):
        baseline = None
        for look,palette,material in [('evening','warm','luminous'),('studio','cool','matte'),('arcade','cool','luminous')]:
            snapshot = build_tv_home('mixed',look=look,action_ids={'stock':1,'hdmi':2},reduced_motion=True)
            compile_example(snapshot)
            appearance = snapshot['definition']['meta']['ozma_ir'].pop('appearance')
            self.assertEqual((appearance['palette'],appearance['material']),(palette,material))
            self.assertEqual(snapshot['definition']['meta']['ozma_ir']['interaction']['mode'],'still')
            if baseline is None:
                baseline = snapshot
            self.assertEqual(snapshot,baseline)

    def test_ir_reference_vectors(self):
        vectors = json.loads((ROOT/'tests/fixtures/display_ir/interaction_motion.json').read_text())
        js = '''import {interactionFromVibe} from './web/display/interaction-motion.js';
            import {readFileSync} from 'node:fs';
            const cases=JSON.parse(readFileSync(0,'utf8'));
            console.log(JSON.stringify(cases.map(v=>interactionFromVibe(v.motion,v.reduced_motion))));'''
        browser = json.loads(subprocess.check_output(['node','--input-type=module','-e',js],
            cwd=ROOT,input=json.dumps(vectors),text=True))
        for vector, actual in zip(vectors,browser,strict=True):
            with self.subTest(vector=vector):
                self.assertEqual(actual,vector['expected'])
                self.assertEqual(interaction_from_vibe(vector['motion'],vector['reduced_motion']),actual)

    def test_presentation_cannot_add_actions_or_override_accessibility(self):
        args = dict(action_ids={'stock':1,'hdmi':2},live={'hdmi':{'vibe':{'motion':['expressive']}}})
        normal = build_tv_home('gaming',**args)
        still = build_tv_home('gaming',reduced_motion=True,**args)
        for result,expected in [(normal,'precise'),(still,'still')]:
            compile_example(result)
            metadata = result['definition'].pop('meta')
            self.assertEqual(metadata['ozma_ir']['interaction'],interaction_from_vibe([expected]))
            self.assertEqual(metadata['ozma_ir']['appearance']['palette'],'cool')
        self.assertEqual(normal,still)
        self.assertIsNone(build_tv_home('gaming',occupied=True,**args))

    def test_transfer_preserves_identity_but_adopts_destination_style(self):
        mesh = MeshActivities(SPEC,{'timer':'clock','build':'worker','review':'editor'})
        for key,owner in mesh.owners.items():
            mesh.observe(owner,key,1,detail='confidential' if key=='review' else '72%')
        keys = frozenset(mesh.owners)
        desktop = Endpoint('desktop','solo','home',keys,keys,{'keyboard'},occupied=False,
                           capabilities={('build','progress','keyboard')})
        panel = Endpoint('panel','shared','ambient',keys,keys,{'touch'},occupied=False,
                         capabilities={('build','progress','touch')})
        mesh.bind('a',desktop)
        mesh.bind('b',panel)
        authority = ComposedOwner('worker','build','instance',lambda *args:True,{'progress':lambda:True})['progress']
        a,b = [ActivityLink(mesh,Seat('local',key),authority) for key in ('a','b')]
        self.assertTrue(a.attach(authority.acquire(a.seat,consent=True),consent=True))
        source = mesh.surface('a',start='build')
        source_action = str(source['definition']['layout']['start_action_id'])
        self.assertEqual(source['definition']['meta']['ozma_ir']['composition']['motifs'],
                         {source_action:'workspace'})
        self.assertIn('confidential',str(source))
        self.assertEqual(source['definition']['meta']['ozma_ir']['interaction'],interaction_from_vibe(['precise']))
        offer = authority.prepare(a.seat,a.binding,b.seat)
        self.assertTrue(b.attach(authority.accept(b.seat,offer,ready=True,consent=True),consent=True))
        ambient = mesh.surface('b')
        self.assertEqual(ambient['definition']['meta']['ozma_ir']['interaction']['mode'],'still')
        self.assertFalse(ambient['definition']['actions'])
        self.assertTrue(mesh.claim('b','timer',consent=True))
        destination = mesh.surface('b',invoked=True,start='build')
        compile_example(destination)
        self.assertNotIn('confidential',str(destination))
        self.assertEqual(source['values']['build.detail'],destination['values']['build.detail'])
        definition = destination['definition']
        self.assertEqual(definition['meta']['ozma_ir']['interaction'],interaction_from_vibe(['fluid']))
        self.assertNotIn('composition',definition['meta']['ozma_ir'])
        self.assertEqual(source['definition']['meta']['ozma_ir']['appearance']['material'],'luminous')
        self.assertEqual(definition['meta']['ozma_ir']['appearance']['material'],'matte')
        actions = {a['key']:a['id'] for a in definition['actions']}
        self.assertEqual(definition['layout']['start_action_id'],actions['build:progress'])
        mesh.bind('b',replace(panel,reduced_motion=True))
        after = mesh.surface('b',invoked=True)
        self.assertEqual(after['definition']['meta']['ozma_ir']['interaction']['mode'],'still')
        self.assertEqual(b.dispatch(definition['version'],actions['build:progress'],'touch',1),'denied')
