"""Explicit, single-use Intent UI controls for paired native Display publications."""
import asyncio
from copy import deepcopy
from dataclasses import dataclass
from typing import Awaitable, Callable
import json
from secrets import token_hex

from . import display_protocol as wire
from .intent_fulfillment import Status, eligible_declarations
from .media_display import CHOICE_SCHEMA, decode_choices
from .media_execution import EDITION, SEEK, TRACKS, MediaExecution
from .mesh_manipulation import ManipulationAction, ManipulationSession
from .mesh_activity_owner import ActivityLink


def _offered(view, payload):
    for edition in view['editions']:
        if edition['id'] != payload['edition_id']:
            continue
        for rep in edition['representations']:
            if rep['id'] == payload['representation_id']:
                return all(payload[key] is None or any(t['id'] == payload[key] for t in rep[group])
                           for key, group in [('audio_id', 'audio'), ('subtitle_id', 'subtitles')])
    return False


class IntentPublication:
    """One paired input, bound to a single published Display target."""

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
        return await self._dispatch(event.action, current)


class AdjustmentPublication(IntentPublication):
    """Pair an owner-generated lighting or timer surface with one approved link.

    read_owner() feeds fresh observations through MeshActivities.observe. Its
    return value is deliberately ignored. Only the owner can change a reading.
    """
    def __init__(self, link, *, modality, read_owner, _surface=None):
        owner = link.authority
        if (owner.scope not in ('brightness','duration') or not callable(read_owner)
                or not isinstance(owner.operation, ManipulationAction)
                or not link.reconcile() or not owner.operation.allowed(link.seat)):
            raise PermissionError('Unavailable adjustment')
        self._link, self._seat = link, link.seat
        self._mesh, self._owner = link.mesh, owner
        self._identity = owner.owner, owner.instance, owner.key, owner.scope
        self._operation, self._binding = owner.operation, link.binding
        self._modality, self._read_owner = modality, read_owner
        self._snapshot = link.mesh.surface(link.seat.endpoint) if _surface is None else deepcopy(_surface)
        if not self._snapshot:
            raise PermissionError('No admitted surface')
        doc = self._snapshot['definition']
        number = owner.operation.number
        self._generation = doc['version']
        activity = link.mesh.activities[owner.key]
        self._revision, self._incarnation = activity.revision, activity.presentation_id
        self._sequence = owner.sequence
        self._action = next((a for a in doc['actions'] if a['id'] == number), None)
        if (not self._action or not self._action.get('permissions') or not self._valid()
                or self._action.get('params_schema') != {owner.scope:'uint'}):
            raise PermissionError('Missing adjustment authority')
        doc['id'] = 'intent-' + token_hex(16)
        doc['meta']['ozma_ir']['composition']['intent_action'] = number
        self._used = False
        self.readback = None

    def _held(self):
        link = self._link
        owner = self._owner
        activity = self._mesh.activities.get(owner.key)
        return (link.mesh is self._mesh and link.authority is owner
                and (owner.owner, owner.instance, owner.key, owner.scope) == self._identity
                and self._mesh.owners.get(owner.key) == owner.owner and activity is not None
                and activity.owner == owner.owner and activity.presentation_id == self._incarnation
                and link.seat == self._seat and link.binding == self._binding
                and owner.operation is self._operation and owner.sequence == self._sequence
                and link.reconcile() and self._operation.allowed(self._seat))

    def _valid(self):
        return self._held() and self._link._resolved(self._generation, self._operation.number, self._modality)

    async def _dispatch(self, invoke, current):
        if not self._valid():
            return 'denied'
        try:
            session = ManipulationSession(self._link, generation=self._generation,
                action_id=self._operation.number, modality=self._modality, revision=self._revision, ttl=4)
        except (ValueError, PermissionError):
            return 'denied'
        self._used = True
        self._sequence += 1
        result = await session.dispatch_invoke(invoke, sequence=self._sequence)
        if result.status not in (Status.FULFILLED, Status.LAUNCHED, Status.UNKNOWN):
            return 'denied'
        if not self._valid() or current() is not True:
            return 'unknown'
        try:
            await asyncio.wait_for(self._read_owner(), 1)
        except Exception:
            return 'unknown'
        reading = session.observed
        if (not reading or reading[0] <= self._revision or not self._valid() or current() is not True):
            return 'unknown'
        self.readback = reading
        requested = session.requested
        return 'confirmed' if result.status == Status.FULFILLED and reading[1] == requested else 'unknown'

    async def successor(self, result, current):
        if (self.readback is None or not self._valid() or not current()
                or self._link.mesh.activities[self._link.authority.key].revision != self.readback[0]):
            return None
        return AdjustmentPublication(self._link, modality=self._modality, read_owner=self._read_owner)


@dataclass(frozen=True)
class AdjustmentStep:
    link: ActivityLink
    target: int
    read_owner: Callable[[], Awaitable[None]]
    required: bool = True
    grant_revision: Callable[[], int] | None = None


class ComposedAdjustment(IntentPublication):
    """A host-authored review and one explicit Apply across independent owners.

    Ordered AdjustmentSteps (or legacy required triples). All must
    already hold the same solo seat. No rollback, retry or ambient execution.
    """
    def __init__(self, title, steps, *, modality, _restoring=False):
        if (not isinstance(title, str) or not title.isprintable() or not title.strip()
                or len(title) > 48 or not isinstance(steps, (list, tuple))
                or not (1 if _restoring else 2) <= len(steps) <= 4):
            raise ValueError('Expected a short title and 2–4 lighting or timer adjustments')
        steps = tuple(AdjustmentStep(*s) if isinstance(s, (tuple, list)) and len(s) == 3 else s for s in steps)
        if any(not isinstance(s, AdjustmentStep) or type(s.required) is not bool
               or (s.grant_revision is not None and not callable(s.grant_revision))
               or s.link.authority.scope not in ('brightness', 'duration') for s in steps):
            raise ValueError('Invalid adjustment step')
        self._plan, self._restoring = steps, _restoring
        first = steps[0].link
        mesh, self._seat = first.mesh, first.seat
        self._mesh = mesh
        if (not self._solo()
                or any(s.link.mesh is not mesh or s.link.seat != self._seat for s in steps)):
            raise PermissionError('Expected one available solo surface')
        if len({s.link.authority.key for s in steps}) != len(steps):
            raise ValueError('Each activity may appear once')
        surface = mesh.surface(self._seat.endpoint)
        if not surface:
            raise PermissionError('Unavailable surface')
        self._steps = []
        self._labels = []
        self._title = title
        self._report = None
        self._changed = {}
        self._grants = {}
        permissions = set()
        for step in steps:
            link, value, reader = step.link, step.target, step.read_owner
            part = AdjustmentPublication(link, modality=modality, read_owner=reader, _surface=surface)
            activity = mesh.activities[link.authority.key]
            hint = part._operation.adjustment((link.authority.key, link.authority.scope), activity)
            if not hint or type(value) is not int or not hint['min'] <= value <= hint['max']:
                raise ValueError('Invalid requested adjustment')
            permissions.update(part._action['permissions'])
            label = surface['values'][link.authority.key + '.label']
            if label in self._labels:
                raise ValueError('Expected distinct activity labels')
            self._labels.append(label)
            self._steps.append((part, value, hint['value']))
            self._grants[part] = self._grant(part, step)
        self._action = dict(id=1, key='apply', label='Restore' if _restoring else 'Apply all',
                            params_schema={}, permissions=sorted(permissions))
        self._available = tuple(bool(g) for g in self._grants.values())
        self._used = not any(self._available) or any(s.required and not ok for s, ok in zip(steps, self._available))
        self._state = 'blocked' if self._used else 'review'
        self._snapshot = self._view()

    @property
    def state(self):
        return self._state

    def _solo(self):
        endpoint = self._mesh.endpoints.get(self._seat.endpoint)
        return (endpoint is not None and endpoint.audience == 'solo' and endpoint.visibility == 'home'
                and endpoint.occupied is False)

    @staticmethod
    def _grant(part, step):
        op = part._operation
        try:
            revision = step.grant_revision() if step.grant_revision is not None else 0
        except Exception:
            return None
        if type(revision) is not int or revision < 0:
            return None
        available = eligible_declarations(op.intent, op.declarations, op.handlers,
                                          lambda d: op.permitted(part._seat, d) is True)
        if not available or len({(d.id, d.revision) for d in available}) != len(available):
            return None
        return (revision, part._owner.admitted, op.permissions, op.granted, op.permitted,
                tuple((d, op.handlers[d.operation]) for d in available))

    def _blocked(self, part, step):
        link = part._link
        if not self._solo() or not part._valid():
            return 'Control unavailable'
        activity = link.mesh.activities[link.authority.key]
        if activity.revision != part._revision:
            hint = part._operation.adjustment((link.authority.key, link.authority.scope), activity)
            if hint:
                self._changed[part] = hint['value']
            return 'Observation changed'
        grant = self._grant(part, step)
        if not grant or not self._grants[part]:
            return 'No eligible provider'
        if grant != self._grants[part]:
            return 'Grant changed'
        return None

    def _view(self):
        children = []
        if self._report is None:
            summary = 'Review in order' if not self._used else 'Cannot apply'
        else:
            count = self._report.count('Confirmed')
            summary = f'{count} of {len(self._steps)} confirmed'
        for index, (part, target, initial) in enumerate(self._steps):
            light = part._link.authority.scope == 'brightness'
            def fmt(n):
                return f'{n}%' if light else f'{n//60}:{n%60:02}'
            label = f'{index + 1}. {self._labels[index]}'
            if any(not s.required for s in self._plan):
                label += ' · Required' if self._plan[index].required else ' · Optional'
            cards = [dict(type='text', label=label, text=f'Requested {fmt(target)}')]
            if self._report is not None:
                status = self._report[index]
                if part.readback is not None:
                    text = f'Observed {fmt(part.readback[1])}'
                elif part in self._changed:
                    status = 'Skipped · Observation changed'
                    text = f'Observed {fmt(self._changed[part])}'
                elif status == 'Unconfirmed':
                    text = 'No fresh reading'
                elif status == 'Declined':
                    text = 'Request declined'
                else:
                    text, status = status, 'Skipped'
                cards.append(dict(type='text', label=status, text=text))
            elif not self._available[index]:
                cards.append(dict(type='text', label=f'Current {fmt(initial)}', text='No eligible provider'))
            else:
                cards.insert(0, dict(type='text', label=label, text=f'Current {fmt(initial)}'))
                cards[1]['label'] = 'Brightness' if light else 'Timer duration'
            children.append(dict(type='row', children=cards))
        composition = dict(mode='grid', anchor='none',
                           comparison='outcome' if self._report is not None else 'review')
        title = f'Restore {self._title}' if self._restoring else self._title
        layout = dict(type='column', name=f'{title} · {summary}', children=children)
        if not self._used:
            composition['intent_action'] = 1
            # Native local navigation never sends a cancellation to either owner.
            review = deepcopy(layout)
            review['children'].append(dict(type='row', children=[
                dict(type='text', label='This screen only', text='Dismiss', navigate='dismissed'),
                dict(type='text', label='Stop on required failure' if any(not s.required for s in self._plan)
                     else 'Stop if unconfirmed', text=self._action['label'], action_id=1)]))
            dismissed = dict(type='column', name=f'{title} · Dismissed locally', children=[
                dict(type='text', label='No request sent', text='Review again', navigate={'back': True})])
            layout.update(start_page='review', pages=dict(review=review, dismissed=dismissed))
        return dict(definition=dict(id='intent-' + token_hex(16), version=1, fields=[], layout=layout,
                    actions=[] if self._used else [self._action], meta={'ozma_ir': {'composition': composition}}),
                    values={})

    async def _dispatch(self, invoke, current):
        if invoke.params or (invoke.HasField('params_json') and invoke.params_json != b'{}'):
            return 'denied'
        self._used = True
        self._state = 'applying'
        # Leave time for the receipt before the receiver's six-second timeout.
        try:
            async with asyncio.timeout(5):
                result = await self._apply(current)
        except TimeoutError:
            result = 'unknown'
        finally:
            self._state = 'ended' if self._restoring else 'stopped'
        if not self._restoring and self._report and 'Confirmed' in self._report and all(
                not s.required or outcome == 'Confirmed' for s, outcome in zip(self._plan, self._report)):
            self._state = 'active'
        return result

    async def _apply(self, current):
        reasons = [self._blocked(part, step) for (part, _, _), step in zip(self._steps, self._plan)]
        if any(reason and step.required for reason, step in zip(reasons, self._plan)):
            self._report = [reason or 'Preflight failed' for reason in reasons]
            return 'denied'
        self._report = ['Earlier step stopped'] * len(self._steps)
        for i, (part, value, _) in enumerate(self._steps):
            step = self._plan[i]
            if current() is not True or not self._solo():
                self._report[i] = 'Review expired'
                break
            reason = reasons[i] or self._blocked(part, step)
            if reason:
                self._report[i] = reason
                if step.required:
                    break
                continue
            message = wire.action_pb2.ActionInvoke(action_id=part._action['id'],
                params_json=wire.canonical_json_bytes({part._link.authority.scope: value}))
            self._report[i] = 'Unconfirmed'
            try:
                result = await part._dispatch(message, lambda: self._solo() and current() is True)
            except Exception:
                result = 'unknown'
            if result != 'confirmed':
                if result == 'denied':
                    self._report[i] = 'Declined'
                if step.required:
                    break
            else:
                self._report[i] = 'Confirmed'
        if all(status == 'Confirmed' for status in self._report):
            return 'confirmed'
        return 'unknown' if any(s in ('Confirmed', 'Unconfirmed') for s in self._report) else 'denied'

    def report(self):
        if (self._state not in ('active', 'stopped', 'ended') or not self._report
                or not self._solo() or not all(part._valid() for part, _, _ in self._steps)):
            return None
        return self._view()

    def end(self, *, propose_restoration=False):
        """Retire once. Only an explicit host request may produce another review."""
        if self._state in ('ended', 'applying'):
            return None
        self._used = True
        self._state = 'ended'
        if propose_restoration is not True or not self._report or not self._solo():
            return None
        candidates = []
        for step, (part, target, initial), status in zip(self._plan, self._steps, self._report):
            if (status != 'Confirmed' or target == initial or step.grant_revision is None
                    or not part._held()):
                continue
            owner = part._owner
            activity = self._mesh.activities[owner.key]
            hint = part._operation.adjustment((owner.key, owner.scope), activity)
            if (hint and (activity.revision, hint['value']) == part.readback
                    and self._grant(part, step) == self._grants[part]):
                candidates.append((part, AdjustmentStep(step.link, initial, step.read_owner,
                                                        grant_revision=step.grant_revision)))
        if not candidates:
            return None
        try:
            proposal = ComposedAdjustment(self._title, [step for _, step in candidates],
                                          modality=candidates[0][0]._modality, _restoring=True)
        except (ValueError, PermissionError):
            return None
        # Building a new surface retires the old input generation. Never rebase
        # an inverse on observations or grants that changed during projection.
        for (old, _), (new, _, value) in zip(candidates, proposal._steps):
            if (not old._held() or (new._revision, value) != old.readback
                    or proposal._grants[new] != self._grants[old]):
                return None
        return proposal



class MediaPublication(IntentPublication):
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

    async def _dispatch(self, invoke, current):
        number = self._action['id']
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


    async def successor(self, result, current):
        if self._project_next is None:
            return None
        observed = self.readback
        if result == 'unknown':
            action, self._uncertain = self._uncertain, None
            if action is None:
                return None
            observed = await asyncio.wait_for(action.reconcile(self._seat, current), 2)
        if observed is None or not current():
            return None
        successor = self._project_next(observed, result)
        if self._operation == SEEK and isinstance(successor, MediaPublication):
            hint = successor._adjust
            if (not hint or hint['max'] != observed.duration
                    or successor._snapshot['values'].get(hint['field']) != observed.position):
                return None
        return successor


class IntentRegistrations:
    """Single-loop host registry. One active registration per paired digest."""
    def __init__(self):
        self._entries = {}

    def register(self, digest, generation, binding):
        if not isinstance(binding, IntentPublication) or binding._used:
            raise ValueError('Expected a new intent publication')
        self._entries[digest] = generation, binding

    def revoke(self, digest):
        self._entries.pop(digest, None)

    def __call__(self, digest, generation):
        version, binding = self._entries.get(digest, (None, None))
        return binding if generation == version else None

    async def refresh(self, publications, expected, binding, result, current):
        """Only the dispatching socket may refresh. Never change the receipt."""
        if not current():
            return False
        if isinstance(binding, ComposedAdjustment):
            report = binding.report()
            if report is None or not current():
                return False
            publications.change('refresh', report, expected=expected)
            self.revoke(expected[0])
            return True
        if result not in ('confirmed','unknown'):
            return False
        successor = await binding.successor(result, current)
        if (type(successor) is not type(binding) or successor._used
                or successor._seat != binding._seat or successor._operation != binding._operation
                or successor._action != binding._action or not current()):
            return False
        # Correlate a fresh observation with the previous presentation. No
        # provider details or input keys are shared with other viewers.
        successor._snapshot['definition']['meta']['ozma_ir']['composition']['observed_after'] = (
            binding._snapshot['definition']['id'])
        snapshot = successor.snapshot()
        digest, generation, _, _ = expected
        publications.change('refresh', snapshot, expected=expected)
        self.register(digest, generation + 1, successor)
        return True


MediaRegistrations = IntentRegistrations
