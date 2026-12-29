"""Explicit, single-use media controls for paired native Display publications."""
import asyncio
from copy import deepcopy
import json
from secrets import token_hex

from . import display_protocol as wire
from .intent_fulfillment import Status
from .media_display import CHOICE_SCHEMA, decode_choices
from .media_execution import EDITION, SEEK, TRACKS, MediaExecution


def _offered(view, payload):
    for edition in view['editions']:
        if edition['id'] != payload['edition_id']:
            continue
        for rep in edition['representations']:
            if rep['id'] == payload['representation_id']:
                return all(payload[key] is None or any(t['id'] == payload[key] for t in rep[group])
                           for key, group in [('audio_id', 'audio'), ('subtitle_id', 'subtitles')])
    return False


class MediaPublication:
    """One per publication, shared across reconnects and concurrent sockets.

    The host provides a fixed operation, authenticated seat and factory for
    MediaExecution. The factory must bind the displayed observation, never a
    replacement player's state. Publish snapshot() once, then register this
    object against the pairing digest and resulting publication generation.
    """
    def __init__(self, snapshot, action_id, operation, *, seat, build, project_next=None):
        self._snapshot = deepcopy(snapshot)
        doc = self._snapshot['definition']
        # InteractionEvent echoes the target ID but carries no version.
        doc['id'] = 'media-' + token_hex(16)
        rows = [a for a in doc['actions'] if a['id'] == action_id]
        composition = doc['meta']['ozma_ir']['composition']
        key = str(action_id)
        if (type(action_id) is not int or action_id <= 0 or len(rows) != 1
                or rows[0].get('requires_confirmation') or not rows[0].get('permissions')
                or not callable(build) or seat is None or operation not in (TRACKS, EDITION, SEEK)):
            raise ValueError('Invalid media publication')
        self._choices = composition.get('choices', {}).get(key)
        self._adjust = composition.get('adjustments', {}).get(key)
        if operation == SEEK:
            valid = (self._choices is None and self._adjust and self._adjust.get('param') == 'seek'
                     and self._adjust.get('unit') == 's' and self._adjust.get('min') == 0
                     and type(self._adjust.get('max')) is int and self._adjust['max'] > 0
                     and rows[0].get('params_schema') == {'seek': 'uint'})
        else:
            valid = self._choices and self._adjust is None and rows[0].get('params_schema') == CHOICE_SCHEMA
        if not valid:
            raise ValueError('Missing or conflicting media control')
        self._action = rows[0]
        composition['media_action'] = action_id
        composition.pop('observed_after', None)
        self._operation, self._seat, self._build = operation, seat, build
        self._project_next = project_next
        self._uncertain = None
        self._used = False
        self.readback = None

    def snapshot(self):
        return deepcopy(self._snapshot)

    async def dispatch(self, frame, data, current):
        if self._used or current() is not True:
            return 'denied'
        _, definition = wire.decode_frame(frame)
        doc = self._snapshot['definition']
        if definition.hash != wire.definition_hash(dict(doc, version=definition.version)):
            return 'denied'
        tag, event = wire.decode_frame(data)
        number = self._action['id']
        if (tag != wire.TAG_INTERACTION_EVENT or event.WhichOneof('event') != 'action'
                or event.target_id != doc['id'] or event.node_id != number
                or event.action.action_id != number or not event.action.idempotency_key):
            return 'denied'
        invoke = event.action
        if self._operation == SEEK:
            if invoke.params or not invoke.HasField('params_json') or len(invoke.params_json) > 64:
                return 'denied'
            try:
                pairs = json.loads(invoke.params_json.decode(), object_pairs_hook=tuple)
            except ValueError:
                return 'denied'
            if (type(pairs) is not tuple or len(pairs) != 1 or pairs[0][0] != 'seek'
                    or type(pairs[0][1]) is not int or not 0 <= pairs[0][1] <= self._adjust['max']):
                return 'denied'
            payload = dict(pairs)
        else:
            payload = decode_choices(invoke, number)
            if not payload or not _offered(self._choices, payload):
                return 'denied'
        # Consume before any await. Reconnection or a different input key must
        # never retry a partial effect or an operation awaiting readback.
        self._used = True
        try:
            action = self._build(payload.copy())
        except (ValueError, LookupError):
            return 'denied'
        if (not isinstance(action, MediaExecution) or action.definition() != self._action
                or not action.matches_request(self._operation, payload)):
            return 'denied'
        try:
            result = await asyncio.wait_for(action.invoke(self._seat, current), 5)
        except Exception:
            result = None
        if current() is not True:
            return 'unknown'
        if result is None or result.status == Status.UNKNOWN:
            if self._project_next is not None:
                self._uncertain = action
            return 'unknown'
        if result.status == Status.FULFILLED and action.readback is not None:
            self.readback = action.readback
            return 'confirmed'
        return 'denied'


class MediaRegistrations:
    """Single-loop host registry. One active registration per paired digest."""
    def __init__(self):
        self._entries = {}

    def register(self, digest, generation, binding):
        if not isinstance(binding, MediaPublication) or binding._used:
            raise ValueError('Expected a new media publication')
        self._entries[digest] = generation, binding

    def revoke(self, digest):
        self._entries.pop(digest, None)

    def __call__(self, digest, generation):
        version, binding = self._entries.get(digest, (None, None))
        return binding if generation == version else None

    async def refresh(self, publications, expected, binding, result, current):
        """Only the dispatching socket may refresh. Never change the receipt."""
        if binding._project_next is None or result not in ('confirmed','unknown') or not current():
            return False
        observed = binding.readback
        if result == 'unknown':
            action, binding._uncertain = binding._uncertain, None
            if action is None:
                return False
            observed = await asyncio.wait_for(action.reconcile(binding._seat, current), 2)
        if observed is None or not current():
            return False
        successor = binding._project_next(observed, result)
        if (not isinstance(successor, MediaPublication) or successor._used
                or successor._seat != binding._seat or successor._operation != binding._operation
                or successor._action != binding._action or not current()):
            return False
        # Correlate a fresh observation with the previous presentation. No
        # provider details or input keys are shared with other viewers.
        successor._snapshot['definition']['meta']['ozma_ir']['composition']['observed_after'] = (
            binding._snapshot['definition']['id'])
        snapshot = successor.snapshot()
        if successor._operation == SEEK:
            hint = successor._adjust
            if (hint['max'] != observed.duration
                    or snapshot['values'].get(hint['field']) != observed.position):
                return False
        digest, generation, _, _ = expected
        publications.change('refresh', snapshot, expected=expected)
        self.register(digest, generation + 1, successor)
        return True
