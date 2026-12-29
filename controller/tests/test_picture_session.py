import asyncio
import unittest

try:
    from picture_session import PICTURE_KEYS, PictureSession
except ModuleNotFoundError:
    from controller.picture_session import PICTURE_KEYS, PictureSession


class FakeAdapter:
    def __init__(self):
        self.identity = dict(device='fake', firmware='1', source='HDMI1',
                             dynamic_range='SDR', mode='Cinema', profile=1)
        self.values = dict(sharpness=5, backlight=30, overscan=False)
        self.writes = []
        self.after_write = None

    async def context(self):
        return self.identity.copy()

    async def read(self, key):
        return self.values[key]

    async def write(self, key, value):
        self.writes.append((key, value))
        self.values[key] = value
        if self.after_write:
            await self.after_write(key, value)


class PictureSessionTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.tv = FakeAdapter()
        self.denied = set()
        self.session = PictureSession(self.tv, lambda k, v: (k, v) not in self.denied)
        self.plan = dict(context=self.tv.identity.copy(), settings=dict(sharpness=0, backlight=50))

    async def test_reversible_and_idempotent(self):
        result = await self.session.start(self.plan)
        self.assertEqual(result['sharpness']['apply'], 'verified')
        with self.assertRaises(RuntimeError):
            await self.session.start(self.plan)
        self.plan['context'].clear()
        result = await self.session.stop()
        self.assertEqual(result['backlight']['restore'], 'verified')
        self.assertEqual(await self.session.stop(), result)
        self.assertEqual(self.tv.writes, [('sharpness', 0), ('backlight', 50),
                                          ('backlight', 30), ('sharpness', 5)])

    async def test_exact_complete_context(self):
        for key in self.tv.identity:
            self.plan['context'] = {**self.tv.identity, key: 'other'}
            with self.assertRaises(ValueError):
                await self.session.start(self.plan)
        self.plan['context'] = {**self.tv.identity, 'profile': True}
        with self.assertRaises(ValueError):
            await self.session.start(self.plan)
        del self.tv.identity['firmware']
        self.plan['context'] = self.tv.identity.copy()
        with self.assertRaises(ValueError):
            await self.session.start(self.plan)
        self.assertFalse(self.tv.writes)

    async def test_allowlist_and_both_grants(self):
        self.assertEqual(PICTURE_KEYS, {'motion_interpolation', 'noise_reduction',
                                       'sharpness', 'local_dimming', 'backlight',
                                       'adaptive_contrast', 'overscan', 'game_mode'})
        self.denied.update({('sharpness', 0), ('backlight', 30)})
        self.plan['settings'].update(mode='Game', source='USB', factory_reset=True,
                                     other=1, game_mode=None, overscan=False)
        report = await self.session.start(self.plan)
        self.assertEqual(report.pop('overscan')['reason'], 'unchanged')
        self.assertTrue(all(item['apply'] == 'skipped' for item in report.values()))
        await self.session.stop()
        self.assertFalse(self.tv.writes)

    async def test_override_and_revocation(self):
        await self.session.start(self.plan)
        self.tv.values['sharpness'] = 7
        self.denied.add(('backlight', 30))
        report = await self.session.stop()
        self.assertEqual(report['sharpness']['restore_reason'], 'override')
        self.assertEqual(report['backlight']['restore_reason'], 'denied')
        self.assertEqual(len(self.tv.writes), 2)

    async def test_context_switch_before_stop(self):
        await self.session.start(self.plan)
        self.tv.identity['source'] = 'HDMI2'
        report = await self.session.stop()
        self.assertTrue(all(item['restore_reason'] == 'context_changed' for item in report.values()))
        self.assertEqual(len(self.tv.writes), 2)

    async def test_missing_original_rolls_back_previous_key(self):
        self.tv.values['backlight'] = None
        with self.assertRaises(ValueError):
            await self.session.start(self.plan)
        self.assertEqual(self.tv.writes, [('sharpness', 0), ('sharpness', 5)])
        self.assertEqual(self.session.diagnostics['backlight']['apply'], 'unknown')

    async def test_context_switch_during_apply(self):
        async def switch(key, value):
            self.tv.identity['mode'] = 'Game'

        self.tv.after_write = switch
        with self.assertRaises(ValueError):
            await self.session.start(self.plan)
        self.assertEqual(self.tv.writes, [('sharpness', 0)])
        self.assertEqual(self.session.diagnostics['sharpness']['restore'], 'skipped')

    async def test_readback_mismatch_preserves_unexpected_value(self):
        async def override(key, value):
            if key == 'backlight':
                self.tv.values[key] = 42

        self.tv.after_write = override
        with self.assertRaises(RuntimeError):
            await self.session.start(self.plan)
        self.assertEqual(self.session.diagnostics['backlight']['apply'], 'unknown')
        self.assertEqual(self.tv.values['backlight'], 42)
        self.assertEqual(self.tv.values['sharpness'], 5)

    async def test_exception_after_commit_and_failed_restore(self):
        async def fail(key, value):
            if key == 'backlight':
                raise OSError

        self.tv.after_write = fail
        with self.assertRaises(OSError):
            await self.session.start(self.plan)
        report = self.session.diagnostics
        self.assertEqual(report['backlight']['restore'], 'unknown')
        self.assertEqual(report['sharpness']['restore'], 'verified')
        self.assertEqual(self.tv.values['backlight'], 30)

    async def test_cancel_after_commit_and_again_during_rollback(self):
        applied, restoring, release = asyncio.Event(), asyncio.Event(), asyncio.Event()

        async def pause(key, value):
            if key == 'backlight':
                (applied if value == 50 else restoring).set()
                await release.wait()

        self.tv.after_write = pause
        task = asyncio.create_task(self.session.start(self.plan))
        await asyncio.wait_for(applied.wait(), 2)
        task.cancel()
        await asyncio.wait_for(restoring.wait(), 2)
        task.cancel()
        release.set()
        with self.assertRaises(asyncio.CancelledError):
            await task
        self.assertEqual(self.tv.values, dict(sharpness=5, backlight=30, overscan=False))
