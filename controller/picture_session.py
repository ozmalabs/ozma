"""Temporary, qualified picture adjustments for one adapter.

start(plan) and stop() return the latest per-key diagnostics. Failures during
start propagate after best-effort rollback; inspect session.diagnostics for
both phases. A grant must cover the requested and original values. The adapter
must supply bounded operations, stable scalar types and device-specific limits.
Separate reads and writes cannot exclude concurrent edits or delayed writes.
"""

import asyncio
from copy import deepcopy
from math import isfinite


PICTURE_KEYS = frozenset({
    'motion_interpolation', 'noise_reduction', 'sharpness', 'local_dimming',
    'backlight', 'adaptive_contrast', 'overscan', 'game_mode',
})
REQUIRED_CONTEXT = ('device', 'firmware', 'source', 'dynamic_range', 'mode')


def _scalar(value):
    return (type(value) in (bool, int) or
            (type(value) is float and isfinite(value)) or
            (type(value) is str and bool(value.strip())))


def _same(a, b):
    if type(a) is not type(b):
        return False
    if isinstance(a, dict):
        return a.keys() == b.keys() and all(_same(a[k], b[k]) for k in a)
    if isinstance(a, (list, tuple)):
        return len(a) == len(b) and all(_same(x, y) for x, y in zip(a, b))
    return a == b


class PictureSession:
    def __init__(self, adapter, grant):
        self._adapter = adapter
        self._grant = grant
        self._lock = asyncio.Lock()
        self._context = None
        self._pending = {}
        self._report = {}

    @property
    def diagnostics(self):
        return deepcopy(self._report)

    async def _check_context(self):
        if not _same(self._context, await self._adapter.context()):
            raise ValueError('picture context changed or does not match plan')

    async def _read(self, key):
        value = await self._adapter.read(key)
        await self._check_context()
        if not _scalar(value):
            raise ValueError(f'unknown value for {key}')
        return value

    async def _write_verify(self, key, value):
        await self._adapter.write(key, value)
        if not _same(await self._read(key), value):
            raise RuntimeError(f'picture readback mismatch for {key}')

    async def start(self, plan):
        async with self._lock:
            if self._context is not None:
                raise RuntimeError('picture session already started')
            self._report = {}
            context = deepcopy(plan.get('context'))
            settings = plan.get('settings')
            if not isinstance(settings, dict) or any(type(k) is not str for k in settings):
                raise ValueError('expected settings dictionary with string keys')
            settings = settings.copy()
            self._report = {k: {'apply': 'skipped', 'reason': 'not_attempted'} for k in settings}
            if type(context) is not dict or not all(_scalar(context.get(k)) for k in REQUIRED_CONTEXT):
                raise ValueError('incomplete picture context')
            self._context = context
            try:
                await self._check_context()
                for key, target in settings.items():
                    self._report[key] = await self._apply(key, target)
            except BaseException:
                await self._finish()
                raise
            return self.diagnostics

    async def _apply(self, key, target):
        if key not in PICTURE_KEYS or not _scalar(target):
            return {'apply': 'skipped', 'reason': 'unsupported'}
        self._report[key] = {'apply': 'unknown'}
        if self._grant(key, target) is not True:
            return {'apply': 'skipped', 'reason': 'denied'}
        await self._check_context()
        original = await self._read(key)
        if _same(original, target):
            return {'apply': 'verified', 'reason': 'unchanged'}
        if self._grant(key, original) is not True or self._grant(key, target) is not True:
            return {'apply': 'skipped', 'reason': 'denied'}
        # The device may commit even if write raises or is cancelled.
        self._pending[key] = (original, target)
        await self._write_verify(key, target)
        return {'apply': 'verified'}

    async def _restore(self):
        for key in reversed(self._pending):
            original, target = self._pending[key]
            entry = self._report[key]
            try:
                if not _same(self._context, await self._adapter.context()):
                    entry.update(restore='skipped', restore_reason='context_changed')
                    continue
                current = await self._read(key)
                if _same(current, original):
                    entry.update(restore='verified')
                elif not _same(current, target):
                    entry.update(restore='skipped', restore_reason='override')
                elif self._grant(key, original) is not True:
                    entry.update(restore='skipped', restore_reason='denied')
                else:
                    await self._write_verify(key, original)
                    entry.update(restore='verified')
            except (Exception, asyncio.CancelledError) as exc:
                entry.update(restore='unknown', restore_reason=type(exc).__name__)

    async def _finish(self):
        # Keep the lock until cleanup finishes, even on repeated cancellation.
        task = asyncio.create_task(self._restore())
        cancelled = False
        try:
            while not task.done():
                try:
                    await asyncio.shield(task)
                except asyncio.CancelledError:
                    cancelled = True
            task.result()
        finally:
            self._pending.clear()
            self._context = None
        if cancelled:
            raise asyncio.CancelledError

    async def stop(self):
        """Restore once, reporting skipped or uncertain results without retrying."""
        async with self._lock:
            if self._context is not None:
                await self._finish()
            return self.diagnostics
