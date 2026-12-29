import json
from pathlib import Path
import subprocess
import unittest

from controller.mesh_hci import project, build_surface
from controller.tv_home import build_tv_home

ROOT = Path(__file__).resolve().parents[2]
SPEC = json.loads((ROOT/'web/display/mesh-workbench.json').read_text())


class SurfaceTests(unittest.TestCase):
    def test_same_contract_in_browser_and_controller(self):
        cases = [dict(profile=profile, audience=audience, activity='review', visibility=v,
                      adaptation=a, invoked=i, occupied=o)
                 for profile in SPEC['profiles'] for audience in ('solo','shared','guest')
                 for v in SPEC['policy']['visibility'] for a in SPEC['policy']['adaptation']
                 for i in (True,False) for o in (True,False)]
        script = '''import {project} from './web/display/mesh-hci.js';
        import {readFileSync} from 'node:fs';
        const [spec,cases]=JSON.parse(readFileSync(0,'utf8'));
        console.log(JSON.stringify(cases.map(opts=>project(spec,opts))));'''
        output = subprocess.check_output(['node','--input-type=module','-e',script], cwd=ROOT,
                                         input=json.dumps([SPEC,cases]),text=True)
        for case,actual in zip(cases,json.loads(output),strict=True):
            profile = case.pop('profile')
            self.assertEqual(project(SPEC,profile,**case),actual)

    def test_same_activity_different_surfaces(self):
        self.assertIsNone(project(SPEC,'desktop'))
        self.assertIsNone(project(SPEC,'panel',occupied=True))
        self.assertIsNone(project(SPEC,'panel',occupied=None))
        panel = build_surface(SPEC,'panel',live=SPEC['activities'],action_ids={'timer':1,'review':2})
        self.assertNotIn('Review changes',json.dumps(panel))
        self.assertEqual(panel['definition']['layout']['start_page'],'ambient')
        desk = build_surface(SPEC,'desktop',live=SPEC['activities'],action_ids={'build':9},
                             audience='solo',invoked=True,admitted={'build'})
        self.assertEqual(set(desk['values']),{'build.label','build.detail','build.level'})
        self.assertEqual(desk['values']['build.level'],72)
        self.assertNotIn('build.level',panel['values'])
        self.assertEqual(desk['values']['build.detail'],panel['values']['build.detail'])
        self.assertEqual(desk['definition']['actions'],[{'key':'build','id':9}])

    def test_no_implicit_replacement_and_explicit_focus_wins(self):
        self.assertIsNone(build_tv_home('gaming',action_ids={},occupied=True))
        self.assertIsNone(build_tv_home('gaming',action_ids={},visibility='quiet'))
        view=project(SPEC,'panel',start='timer',activity='mix')
        self.assertEqual(view['start'],'timer')
        self.assertEqual(project(SPEC,'panel',activity='mix')['start'],'monitor')
        self.assertEqual(project(SPEC,'panel',activity='mix',adaptation='fixed')['start'],'timer')
