import asyncio
from datetime import datetime, timedelta, timezone

import pytest

from controller.appliance_catalog import SensorObservation


class Observer:
    instance = 'fixture'

    def __init__(self, entity):
        self.entities = {entity}
        self.entity = entity
        self.events = asyncio.Queue()

    async def records(self):
        while True:
            record = await self.events.get()
            if record is None:
                return
            yield dict(record, instance=self.instance)

    def send(self, value, *, snapshot=False, age=0):
        state = None if value is None else {
            'entity_id': self.entity, 'state': value, 'attributes': {'private': 'hidden'},
            'last_updated': (datetime.now(timezone.utc) - timedelta(seconds=age)).isoformat(),
        }
        self.events.put_nowait(dict(kind='snapshot', states=[state]) if snapshot else
                               dict(kind='state_changed', entity_id=self.entity, state=state))


def test_observe_rename_revoke_and_disconnect():
    async def exercise():
        screens = [[], []]
        binding = SensorObservation(*(lambda text, expiry, s=s: s.append((text, expiry)) for s in screens))
        old, new = Observer('sensor.example'), Observer('sensor.renamed')
        binding.bind(old, old.entity)
        old.send('19', snapshot=True)
        await asyncio.sleep(0)
        assert screens[0][-1][0] == '19'
        old.send(None)
        await asyncio.sleep(0)
        assert screens[0][-1] == ('', 0)
        binding.bind(new, new.entity)
        old.send('private')
        new.send('20', snapshot=True)
        await asyncio.sleep(0)
        assert screens[0][-1][0] == '20'
        binding.revoke()
        new.send('private')
        await asyncio.sleep(0)
        assert screens[0][-1] == ('', 0)
        assert 'private' not in repr(screens)
        new = Observer('sensor.renamed')
        task = binding.bind(new, new.entity)
        new.send('21', snapshot=True)
        new.events.put_nowait(None)
        await task
        assert screens[0][-2][0] == '21'
        assert screens[0][-1] == ('', 0)
        assert screens[0] == screens[1]
        new.entities.add('sensor.extra')
        with pytest.raises(ValueError):
            binding.bind(new, new.entity)

    asyncio.run(exercise())


def test_stale_snapshot_and_timeout():
    async def exercise():
        screen = asyncio.Queue()
        binding = SensorObservation(lambda text, expiry: screen.put_nowait(text), max_age=0.05)
        observer = Observer('sensor.example')
        binding.bind(observer, observer.entity)
        observer.send('old', snapshot=True, age=10)
        observer.send('fresh')
        async with asyncio.timeout(1):
            assert [await screen.get() for _ in range(4)] == ['', '', 'fresh', '']
        binding.revoke()

    asyncio.run(exercise())
