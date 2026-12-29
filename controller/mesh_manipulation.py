"""Owner-local gestures on an authenticated ActivityLink, on one event loop.

Create one session per gesture against the displayed owner revision. The host
registers a dedicated action per scope; only its scalar argument is variable.
No gesture writes MeshActivities. Feed trusted observations through observe()
with level=percent for lights or duration=seconds for timers.
"""
import asyncio
from copy import copy
import json

from .intent_fulfillment import Result, Status
from .mesh_intent import IntentAction


_LIMITS = {('lights', 'brightness'): (0, 100), ('lighting', 'brightness'): (0, 100),
           ('timer', 'duration'): (1, 86400)}


def _denied():
    return Result(Status.REJECTED, 'Manipulation unavailable.')


class ManipulationAction(IntentAction):
    """Like IntentAction, with trusted async handlers (declaration, integer).

    The normal parameterless ActivityLink route cannot commit a gesture.
    """
    def __init__(self, *args, presets=None, **kwargs):
        super().__init__(*args, **kwargs)
        # Host-only callback: resolve preferences for the authorised seat at
        # projection time. Never cache a person's choices on the shared action.
        if presets is not None and not callable(presets):
            raise ValueError('Expected a seat-specific preset provider')
        self._presets = presets

    def presets(self, seat, slot):
        if self._presets is None or slot not in _LIMITS:
            return None
        if not self.allowed(seat):
            return []
        try:
            rows = self._presets(seat, slot)
        except (LookupError, OSError, ValueError):
            return []
        if not isinstance(rows, list) or len(rows) > 6:
            return []
        low, high = _LIMITS[slot]
        result = []
        for row in rows:
            if not isinstance(row, dict) or set(row) != {'label','value'}:
                return []
            label, value = row['label'], row['value']
            if (type(value) is not int or not low <= value <= high or not isinstance(label,str)
                    or not label.isprintable() or label.strip()!=label or not 1 <= len(label) <= 12
                    or any(r['label']==label or r['value']==value for r in result)):
                return []
            result.append(dict(label=label,value=value))
        return result

    def adjustment(self, slot, item):
        if slot[1] == 'seek' and item.media is not None:
            return dict(field=slot[0]+'.position', param='seek', min=0, max=item.media.duration,
                        step=1, unit='s', value=item.media.position)
        if slot not in _LIMITS:
            return None
        low, high = _LIMITS[slot]
        timer = slot[1] == 'duration'
        value = item.duration if timer else item.level
        if type(value) is not int or not low <= value <= high:
            return None
        return dict(field=slot[0]+('.duration' if timer else '.level'), param=slot[1],
                    min=low, max=high, step=1, unit='s' if timer else '%', value=value)

    async def invoke(self, seat, current):
        return _denied()

    async def _commit(self, seat, current, value):
        # Bind the scalar to this invocation only. Keep the existing typed
        # resolver, permissions and exception handling, but never try a second
        # provider after entering one handler, even on UNAVAILABLE.
        bound = copy(self)
        sent = False

        async def send(item):
            nonlocal sent
            if sent or not current():
                return _denied()
            sent = True
            return await self.handlers[item.operation](item, value)

        bound.handlers = {op: send for op in self.handlers}
        return await IntentAction.invoke(bound, seat, lambda: not sent and current())


class ManipulationSession:
    """A fixed deadline, one replaceable preview and at most one dispatch.

    Invalid registration raises ValueError; stale/unauthorised starts raise
    PermissionError. Preview returns a bool. Both commit routes return Result.
    ack is the provider/fulfilment result, never evidence of observed state.
    allow_progress accepts contiguous progress after an exact seek start only;
    it requires a trusted owner timeline_epoch and never extends the deadline.
    """
    def __init__(self, link, *, generation, action_id, modality, revision, ttl=10, allow_progress=False):
        owner = link.authority
        self._slot = owner.key, owner.scope
        if type(allow_progress) is not bool or (allow_progress and owner.scope != 'seek'):
            raise ValueError('Progress continuity is only available for seek')
        if ((self._slot not in _LIMITS and owner.scope != 'seek') or not isinstance(owner.operation, ManipulationAction)
                or type(ttl) is not int or not 1 <= ttl <= 60):
            raise ValueError('Expected a bounded manipulation action and 1..60 second lifetime')
        self._link = link
        self._owner = owner
        self._identity = owner.owner, owner.instance
        self._binding = link.binding
        self._action = owner.operation
        self._route = generation, action_id, modality
        self._revision = revision
        self._allow_progress = False  # Always require the current revision at start.
        self._sequence = owner.sequence
        self._deadline = owner.clock() + ttl
        self._draft = self._ack = self._requested = None
        self._state = 'open'
        if type(revision) is not int or action_id != self._action.number or not self._current():
            raise PermissionError('Stale or unavailable manipulation')
        item = self._activity()
        if item is None or (allow_progress and item.progress_since is None):
            raise PermissionError('Missing timeline observation')
        self._allow_progress = allow_progress
        hint = self._action.adjustment(self._slot, item)
        if hint is None:
            raise PermissionError('Missing observation')
        self._limits = hint['min'], hint['max']

    def _activity(self):
        link, owner = self._link, self._owner
        if (link.authority is not owner or owner.operation is not self._action
                or (owner.owner, owner.instance) != self._identity
                or (owner.key, owner.scope) != self._slot
                or link.mesh.owners.get(owner.key) != owner.owner
                or not self._binding or link.binding != self._binding
                or link.seat != self._binding.seat or not link.reconcile()):
            return None
        item = link.mesh.activities.get(owner.key)
        return item if item and item.owner == owner.owner else None

    def _current(self):
        item = self._activity()
        if item is None:
            return False
        progress = (self._allow_progress and item.progress_since is not None
                    and item.progress_since <= self._revision < item.revision)
        return ((item.revision == self._revision or progress)
                and self._owner.sequence == self._sequence
                and self._owner.clock() < self._deadline
                and self._link._resolved(*self._route))

    @property
    def observed(self):
        """Latest admitted (revision, value), including conflicting observations."""
        item = self._activity()
        if item is not None:
            if self._slot[1] == 'seek':
                return (item.revision, item.media.position) if item.media else None
            value = item.duration if self._slot[1] == 'duration' else item.level
            if value is not None:
                return item.revision, value
        return None

    @property
    def requested(self):
        return self._requested

    @property
    def ack(self):
        return self._ack

    @property
    def state(self):
        if self._state == 'open' and not self._current():
            self._state = 'stale'
            self._draft = None
        return self._state

    @property
    def draft(self):
        return self._draft if self.state == 'open' else None

    def preview(self, value):
        low, high = self._limits
        if self.state != 'open' or type(value) is not int or not low <= value <= high:
            return False
        self._draft = value
        return True

    def cancel(self):
        if self.state != 'open':
            return False
        self._draft = None
        self._state = 'cancelled'
        return True

    async def dispatch_invoke(self, invoke, *, sequence):
        """Explicit commit from a decoded Display ActionInvoke on this stream."""
        if invoke.action_id != self._route[1] or (invoke.params and invoke.HasField('params_json')):
            return _denied()
        raw = invoke.params_json if invoke.HasField('params_json') else invoke.params
        if not raw or len(raw) > 128:
            return _denied()
        # Preserve duplicate keys (the generic params decoder folds them).
        try:
            pairs = json.loads(raw.decode('utf-8'), object_pairs_hook=tuple)
        except ValueError:
            return _denied()
        if (type(pairs) is not tuple or len(pairs) != 1 or pairs[0][0] != self._slot[1]
                or type(sequence) is not int or sequence <= self._sequence
                or not self.preview(pairs[0][1])):
            return _denied()
        return await self.commit(sequence=sequence)

    async def commit(self, *, sequence):
        value = self.draft
        if value is None or not self._owner._consume(self._link.seat, self._binding, sequence):
            return _denied()
        self._sequence = sequence
        self._requested = value
        self._draft = None
        self._state = 'pending'
        unknown = Result(Status.UNKNOWN, 'Manipulation outcome unknown.')
        try:
            remaining = min(self._deadline, self._owner.expires) - self._owner.clock()
            async with asyncio.timeout(remaining) as timeout:
                result = await self._action._commit(self._link.seat, self._current, value)
            self._ack = result if not timeout.expired() and isinstance(result.status, Status) else unknown
        except asyncio.CancelledError:
            self._ack = unknown
            raise
        except Exception:
            self._ack = unknown
        finally:
            self._state = 'unknown' if self._ack and self._ack.status == Status.UNKNOWN else 'closed'
        return self._ack
