import json
import subprocess
import unittest
from pathlib import Path

from controller.appliance_publish import compile_example
from controller.display_protocol import decode_action_invoke
from controller.intent_fulfillment import Declaration, Intent, Operation, Result, Status
from controller.mesh_activity import Endpoint, MeshActivities
from controller.mesh_activity_owner import ActivityLink, ComposedOwner, Seat
from controller.mesh_intent import IntentAction
from controller.tests.test_mesh_hci import SPEC

FIXTURE = json.loads((Path(__file__).resolve().parents[2] / 'tests/fixtures/display_ir/mesh_intent.json').read_text())


class IntentUI(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.mesh = MeshActivities(SPEC, {'build':'worker'})
        self.mesh.observe('worker','build',1,detail='Running')
        self.permissions = set()
        for name,role,mode in [('desktop','desktop','keyboard'),('panel','panel','touch')]:
            self.mesh.bind(name,Endpoint(role,'shared','home',{'build'},{'build'},{mode},occupied=False,
                                        capabilities={('build','progress',mode)}))
            self.permissions.add((name,'job.read'))
        self.op = Operation(contract='fixture',revision='1',name='read-progress')
        intent = Intent(scope='workshop',subject='build',outcome='observe-progress',evidence='fresh-percent')
        self.intents = {'current-build':intent}
        first = Declaration(**intent.model_dump(exclude_none=True),operation=self.op,id='one',revision='1',provider='local')
        self.declarations = [first.model_copy(update={'id':'wrong','evidence':'cached'}),first,
                             first.model_copy(update={'id':'two','provider':'alternate'})]
        self.calls = []
        self.blocked = set()
        self.responses = [Status.UNAVAILABLE,Status.FULFILLED]
        self.action = self.register(FIXTURE['ref'])
        self.owner = ComposedOwner('worker','build','run-1',lambda *args:True,{'progress':self.action})['progress']
        self.desk = ActivityLink(self.mesh,Seat('host','desktop'),self.owner)
        self.panel = ActivityLink(self.mesh,Seat('host','panel'),self.owner)
        self.assertTrue(self.desk.attach(self.owner.acquire(self.desk.seat,consent=True),consent=True))
        self.version = self.show(self.desk)

    def register(self,ref):
        return IntentAction(ref,self.intents,self.declarations,{self.op:self.handle},
                            granted=lambda seat,p:(seat.endpoint,p) in self.permissions,
                            permitted=lambda seat,d:d.provider not in self.blocked)

    async def handle(self, declaration):
        self.calls.append(declaration.provider)
        response = self.responses.pop(0)
        if callable(response):
            response = response()
        return Result(response,'fixture')

    def show(self,link):
        snapshot = self.mesh.surface(link.seat.endpoint)
        compile_example(snapshot)
        self.assertEqual(snapshot['definition']['actions'],[FIXTURE['compiled']])
        self.assertNotIn('current-build',str(snapshot))
        self.assertNotIn('alternate',str(snapshot))
        return snapshot['definition']['version']

    def transfer(self):
        offer = self.owner.prepare(self.desk.seat,self.desk.binding,self.panel.seat)
        binding = self.owner.accept(self.panel.seat,offer,ready=True,consent=True)
        self.assertTrue(self.panel.attach(binding,consent=True))

    async def test_one_intent_two_presentations(self):
        self.assertEqual(self.desk.dispatch(self.version,41,'keyboard',1),'denied')
        result = await self.desk.dispatch_intent(self.version,41,'keyboard',1)
        self.assertEqual(result.status,Status.FULFILLED)
        self.assertEqual(self.calls,['local','alternate'])
        self.transfer()
        version = self.show(self.panel)
        self.blocked.add('local')
        self.responses = [Status.LAUNCHED]
        for link,v,mode in [(self.desk,self.version,'keyboard'),(self.panel,version,'keyboard')]:
            self.assertEqual((await link.dispatch_intent(v,41,mode,2)).status,Status.REJECTED)
        self.assertEqual((await self.panel.dispatch_intent(version,41,'touch',1)).status,Status.LAUNCHED)
        self.assertEqual(self.calls,['local','alternate','alternate'])

    async def test_transfer_during_fallback(self):
        def move():
            self.transfer()
            return Status.UNAVAILABLE
        self.responses = [move,Status.FULFILLED]
        result = await self.desk.dispatch_intent(self.version,41,'keyboard',1)
        self.assertEqual(result.status,Status.UNAVAILABLE)
        self.assertEqual(self.calls,['local'])

    async def test_browser_action_invoke_on_bound_stream(self):
        script = '''import {encodeActionInvoke} from './web/display/protocol.js';
        process.stdout.write(encodeActionInvoke(JSON.parse(process.argv[1])));'''
        for params,status in [({'intent':'other'},Status.REJECTED),({},Status.FULFILLED)]:
            wire = subprocess.check_output(['node','--input-type=module','-e',script,
                json.dumps({'actionId':41,'params':params})],cwd=Path(__file__).resolve().parents[2])
            result = await self.desk.dispatch_invoke(decode_action_invoke(wire),generation=self.version,
                                                    modality='keyboard',sequence=1)
            self.assertEqual(result.status,status)
        self.assertEqual(self.calls,['local','alternate'])

    async def test_uncertainty_and_replay(self):
        def lost():
            raise TimeoutError()
        self.responses = [lost,Status.FULFILLED]
        for expected in (Status.UNKNOWN,Status.REJECTED):
            result = await self.desk.dispatch_intent(self.version,41,'keyboard',1)
            self.assertEqual(result.status,expected)
        self.assertEqual(self.calls,['local'])

    async def test_revoked_permission(self):
        self.permissions.clear()
        result = await self.desk.dispatch_intent(self.version,41,'keyboard',1)
        self.assertEqual(result.status,Status.REJECTED)
        self.assertEqual(self.mesh.surface('desktop')['definition']['actions'],[])
        self.assertEqual(self.calls,[])

    def test_invalid_ref_and_collision(self):
        for params in ({'intent':'unknown'},{'intent':'current-build','provider':'alternate'}):
            with self.assertRaises(ValueError):
                self.register(dict(FIXTURE['ref'],params=params))
        with self.assertRaises(ValueError):
            ComposedOwner('worker','build','run',lambda *args:True,{'a':self.action,'b':self.action})
