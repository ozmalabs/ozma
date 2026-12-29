import json
import subprocess
import unittest

from controller.appliance_publish import compile_example
from controller.mesh_activity import Endpoint, MeshActivities
from controller.mesh_activity_providers import observe_timer, observe_job, observe_brightness
from controller.mesh_hci import reading_from_vibe
from controller.tests.test_mesh_hci import ROOT
from controller.tv_home import SPEC, build_tv_home


class Readings(unittest.TestCase):
    def test_vectors(self):
        cases=json.loads((ROOT/'tests/fixtures/display_ir/activity_readings.json').read_text())
        script='''import {readingFromVibe} from './web/display/mesh-hci.js';
          import {readFileSync} from 'node:fs';
          console.log(JSON.stringify(JSON.parse(readFileSync(0,'utf8')).map(v=>readingFromVibe(v.keywords,v.motif))));'''
        results=json.loads(subprocess.check_output(['node','--input-type=module','-e',script],cwd=ROOT,
                                                   input=json.dumps(cases),text=True))
        for case,actual in zip(cases,results,strict=True):
            self.assertEqual(actual,case['expected'])
            self.assertEqual(reading_from_vibe(case['keywords'],case['motif']),actual)

    def test_typed_values_keep_stable_bindings(self):
        baseline=None
        for value in (0,50,100):
            snapshot=build_tv_home('mixed',action_ids={'timer':73,'stock':1},live={'timer':{'level':value}})
            compile_example(snapshot)
            doc=snapshot['definition']
            self.assertEqual(doc['meta']['ozma_ir']['composition']['readings'],
                             {'73':{'field':'timer.level','kind':'remaining'}})
            self.assertEqual(snapshot['values']['timer.level'],value)
            self.assertEqual(next(f['type'] for f in doc['fields'] if f['key']=='timer.level'),'uint')
            if baseline is None: baseline=doc
            self.assertEqual(doc,baseline)

    def test_invalid_unavailable_and_private_data(self):
        for state in [{'level':v} for v in (False,None,1.2,-1,101,'50')]+[
                {'level':22,'private':True},{'level':90,'available':False},{'detail':'44%'}]:
            snapshot=build_tv_home('mixed',action_ids={'timer':7,'stock':1},live={'timer':state})
            self.assertNotIn('timer.level',str(snapshot))
            self.assertNotIn('readings',snapshot['definition']['meta']['ozma_ir']['composition'])

    def test_owner_observations_and_expiry(self):
        now=[0]
        keys={'timer','lights','job'}
        mesh=MeshActivities(json.loads(SPEC.read_text()),{key:'studio' for key in keys},clock=lambda:now[0])
        mesh.bind('desk',Endpoint('mixed','solo','home',keys,keys,{'keyboard'},occupied=False))
        observe_job(mesh,'studio','job',1,phase='running',percent=32)
        observe_timer(mesh,'studio','timer',1,remaining=1,duration=3600)
        observe_brightness(mesh,'studio','lights',1,percent=0)
        for key in keys: self.assertTrue(mesh.claim('desk',key,consent=True))
        snapshot=mesh.surface('desk')
        compile_example(snapshot)
        self.assertEqual({k:v for k,v in snapshot['values'].items() if k.endswith('.level')},
                         {'timer.level':1,'lights.level':0,'job.level':32})
        with self.assertRaises(ValueError): observe_brightness(mesh,'studio','lights',2,percent=True)
        with self.assertRaises(ValueError): observe_timer(mesh,'studio','timer',2,remaining=60,duration=0)
        observe_job(mesh,'studio','job',2,phase='failed')
        self.assertNotIn('job.level',str(mesh.surface('desk')))
        now[0]=31
        self.assertIsNone(mesh.surface('desk'))
