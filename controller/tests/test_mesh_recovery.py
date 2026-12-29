import json
import tempfile
import unittest
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock

from controller.mesh_activity import Endpoint, MeshActivities
from controller.mesh_activity_providers import MoonfinActivity, observe_job
from controller.mesh_activity_store import ActivityJournal

SPEC = json.loads((Path(__file__).resolve().parents[2]/'web/display/tv-home/profiles.json').read_text())
KEYS = frozenset({'film','job'})
DESK = Endpoint('mixed','solo','home',KEYS,KEYS,{'keyboard'},KEYS,False)


class Recovery(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name)/'local.sqlite'
        self.now = 0

    def start(self):
        journal = ActivityJournal(self.path,wall=lambda:1000+self.now)
        self.addCleanup(journal.close)
        m = MeshActivities(SPEC,{'film':'player','job':'worker'},clock=lambda:self.now,
                           journal=journal,read_only={'film'})
        m.bind('desk',DESK)
        return m

    def test_restart_fences_authority_and_duplicate_alerts(self):
        m = self.start()
        observe_job(m,'worker','job',1,phase='running',percent=80)
        self.assertTrue(m.claim('desk','job',consent=True))
        old=m.surface('desk')['definition']['version']
        self.assertEqual(m.route('one','job',['desk'],deadline=25),'desk')
        self.now=4
        fresh=self.start()
        with self.assertRaises(RuntimeError): m.resolve('desk',old,2,'keyboard')
        with self.assertRaises(RuntimeError): m.route('two','job',['desk'],deadline=25)
        self.assertIsNone(fresh.surface('desk'))
        with self.assertRaises(ValueError): observe_job(fresh,'worker','job',1,phase='running')
        observe_job(fresh,'worker','job',2,phase='complete')
        self.assertIsNone(fresh.route('one','job',['desk'],deadline=25))
        self.assertEqual(fresh.surface('desk')['definition']['actions'],[])
        self.assertTrue(fresh.claim('desk','job',consent=True))
        version=fresh.surface('desk')['definition']['version']
        self.assertGreater(version,old)
        self.assertIsNone(fresh.resolve('desk',old,2,'keyboard'))
        self.assertEqual(fresh.resolve('desk',version,2,'keyboard'),('worker','job'))
        observe_job(fresh,'worker','job',3,phase='queued',replaced=True)
        self.assertIsNone(fresh.resolve('desk',version,2,'keyboard'))
        self.assertNotIn(b'Running',self.path.read_bytes())

    async def test_provider_heartbeat_outage_expiry_and_stop(self):
        m=self.start()
        provider=MoonfinActivity(m,'device',owner='player',key='film',ttl=10)
        row={'DeviceId':'device','Id':'session','NowPlayingItem':{'Id':'private-id','Name':'private-title','Type':'Movie'},
             'PlayState':{'IsPaused':False,'PlayMethod':'DirectPlay'}}
        router=SimpleNamespace(moonfin_sessions=AsyncMock(side_effect=[[row],[row],TimeoutError()]))
        self.assertEqual((await provider.sample(router))['event'],'start')
        self.assertFalse(m.claim('desk','film',consent=True))
        self.now=9
        self.assertIsNone(await provider.sample(router))
        self.now=12
        with self.assertRaises(TimeoutError): await provider.sample(router)
        snapshot=m.surface('desk')
        self.assertEqual(snapshot['values']['film.detail'],'Playing')
        self.assertNotIn('private-',str(snapshot))
        self.now=20
        self.assertIsNone(m.surface('desk'))
        row['PlayState']['IsPaused']=True
        provider.update([row])
        self.assertEqual(m.surface('desk')['values']['film.detail'],'Paused')
        self.assertEqual(provider.update([])['event'],'stop')
        self.assertIsNone(m.surface('desk'))
        self.assertNotIn(b'private-',self.path.read_bytes())

    def test_end_watermark_and_boundaries(self):
        m=self.start()
        observe_job(m,'worker','job',5,phase='removed')
        m.journal.close()
        fresh=self.start()
        self.assertEqual(fresh.revisions['job'],5)
        self.assertEqual(fresh.activities,{})
        with self.assertRaises(ValueError): observe_job(fresh,'worker','job',6,phase='running',percent=101)
        with self.assertRaises(ValueError): MoonfinActivity(fresh,'device',owner='worker',key='job')

    def test_one_shot_delivery_cancellation_and_restart(self):
        m = self.start()
        observe_job(m,'worker','job',1,phase='complete')
        for token in ('ok','busy','restart'):
            self.assertEqual(m.route(token,'job',['desk'],deadline=20),'desk')
        self.assertIsNone(m.take_notice('ok','wrong'))
        self.assertEqual(m.take_notice('ok','desk'),'job')
        self.assertIsNone(m.take_notice('ok','desk'))
        m.bind('desk',replace(DESK,occupied=True))
        m.bind('desk',DESK)
        self.assertIsNone(m.take_notice('busy','desk'))
        self.assertIsNone(m.route('busy','job',['desk'],deadline=20))
        self.assertEqual(m.route('pending','job',['desk'],deadline=20),'desk')
        fresh = self.start()
        observe_job(fresh,'worker','job',2,phase='complete')
        self.assertIsNone(fresh.take_notice('pending','desk'))
        self.assertIsNone(fresh.route('pending','job',['desk'],deadline=20))
