"""Owner-side arbitration for authenticated controller links, on one serial event loop.

Objects below carry no credentials. The transport supplies peer identity and the
host supplies the grant check. Only the application owner may commit an effect.
"""
from dataclasses import dataclass
from time import monotonic
from .mesh_activity import CapabilityClaim
from .mesh_intent import IntentAction
from .intent_fulfillment import Result, Status


@dataclass(frozen=True)
class Seat:
    peer: str
    endpoint: str


@dataclass(frozen=True)
class Binding:
    instance: str
    term: int
    seat: Seat
    scope: str | None = None


@dataclass(frozen=True)
class Transfer:
    source: Binding
    target: Seat
    serial: int


class ActivityOwner:
    """One live instance per activity. Timeouts use only the owner's clock."""

    def __init__(self, owner, key, instance, admitted, *, clock=monotonic, ttl=15, scope=None, operation=None):
        if not all(isinstance(s, str) and s.strip() for s in (owner, key, instance)):
            raise ValueError('Require owner, activity and fresh instance ID')
        if type(ttl) is not int or not 1 <= ttl <= 60:
            raise ValueError('Expected 1..60 second authority lifetime')
        if scope is not None and (not isinstance(scope,str) or not scope.isidentifier()
                                  or len(scope)>32 or not (callable(operation) or isinstance(operation,IntentAction))):
            raise ValueError('Expected a named capability and trusted operation')
        self.scope, self.operation = scope, operation
        self.owner, self.key, self.instance = owner, key, instance
        self.admitted, self.clock, self.ttl = admitted, clock, ttl
        self.term = self.serial = self.sequence = 0
        self.binding = self.pending = None
        self.expires = self.offer_expires = 0

    def _set(self, seat):
        self.term += 1
        self.sequence = 0
        self.binding = Binding(self.instance, self.term, seat, self.scope) if seat else None
        self.expires = self.clock() + self.ttl
        self.pending = None
        return self.binding

    def _allowed(self, seat):
        return (isinstance(seat, Seat) and bool(seat.peer) and bool(seat.endpoint)
                and self.admitted(seat, self.key) is True
                and (not isinstance(self.operation,IntentAction) or self.operation.allowed(seat)))

    def current(self):
        if self.binding and (self.clock() >= self.expires or not self._allowed(self.binding.seat)):
            self._set(None)
        if self.pending and (self.clock() >= self.offer_expires or not self._allowed(self.pending.target)):
            self.pending = None
        return self.binding

    def acquire(self, seat, *, consent):
        if self.current() or consent is not True or not self._allowed(seat):
            return None
        return self._set(seat)

    def _holds(self, seat, binding):
        return self.current() is not None and binding == self.binding and self.binding.seat == seat

    def renew(self, seat, binding):
        if not self._holds(seat, binding):
            return False
        self.expires = self.clock() + self.ttl
        return True

    def release(self, seat, binding):
        if not self._holds(seat, binding):
            return False
        self._set(None)
        return True

    def prepare(self, seat, binding, target):
        if (not self._holds(seat, binding) or self.pending or target == seat
                or not self._allowed(target)):
            return None
        self.serial += 1
        self.pending = Transfer(binding, target, self.serial)
        self.offer_expires = min(self.expires, self.clock() + 10)
        return self.pending

    def accept(self, seat, offer, *, ready, consent):
        self.current()
        if not self.pending or self.pending != offer or self.pending.target != seat:
            return None
        self.pending = None
        if ready is not True or consent is not True:
            return None
        return self._set(seat)

    def _consume(self, seat, binding, sequence):
        if not self._holds(seat,binding) or type(sequence) is not int or sequence <= self.sequence:
            return False
        self.sequence = sequence
        return True

    def commit(self, seat, binding, sequence, effect=None):
        """Check at execution, never at enqueue. effect is a trusted synchronous callback."""
        if self.scope is not None:
            if effect is not None:
                return 'denied'
            effect = self.operation
        if not callable(effect) or not self._consume(seat,binding,sequence):
            return 'denied'
        try:
            ok = effect()
        except Exception:
            return 'unknown'
        return 'confirmed' if ok is True else 'rejected' if ok is False else 'unknown'


class ParticipatingOwner(ActivityOwner):
    """Opt-in whole-activity authority. The application supplies all policies and effects."""

    def __init__(self, owner, key, instance, admitted, *, participate, destination,
                 can_move, move, clock=monotonic, ttl=15):
        super().__init__(owner, key, instance, admitted, clock=clock, ttl=ttl)
        self.participate, self.can_move, self._move = participate, can_move, move
        self._members = {}
        self._disconnected = None
        self._moving = False
        self.observe_destination(destination)

    @staticmethod
    def _label(value):
        return isinstance(value, str) and value.isprintable() and bool(value.strip()) and len(value) <= 64

    def observe_destination(self, destination):
        """Trusted application readback, including settlement of an uncertain move."""
        if self._moving or not self._label(destination):
            raise ValueError('Expected a settled execution destination')
        self.destination = destination
        self._refresh()

    def _refresh(self):
        for link in self._members.values():
            link.mesh._invalidate(link.seat.endpoint)

    def _member(self, seat):
        link = self._members.get(seat)
        return link is not None and link.joined()

    def acquire(self, seat, *, consent):
        if self._member(seat):
            return super().acquire(seat, consent=consent)

    def _holds(self, seat, binding):
        return binding != self._disconnected and self._member(seat) and super()._holds(seat, binding)

    def prepare(self, seat, binding, target):
        if self._member(target):
            return super().prepare(seat, binding, target)

    def accept(self, seat, offer, *, ready, consent):
        if self.pending and self.pending.target == seat and self.pending == offer:
            ready = ready is True and self._member(seat) and self._member(offer.source.seat)
        return super().accept(seat, offer, ready=ready, consent=consent)

    def _consume(self, seat, binding, sequence):
        return (not self._moving and self.destination is not None
                and super()._consume(seat, binding, sequence))

    def move_execution(self, seat, binding, sequence, destination, *, ready, consent):
        if (ready is not True or consent is not True or not self._label(destination)
                or destination == self.destination or not self._holds(seat, binding)
                or self.can_move(seat, self.key, destination) is not True
                or not self._consume(seat, binding, sequence)):
            return 'denied'
        # Fence even cancellation or loss of the acknowledgement after the effect.
        previous, self.destination = self.destination, None
        self._moving = True
        try:
            result = self._move(destination)
            if result is True:
                self.destination = destination
                return 'confirmed'
            if result is False:
                self.destination = previous
                return 'rejected'
        except Exception:
            return 'unknown'
        finally:
            self._moving = False
            self._refresh()
        return 'unknown'


class ComposedOwner:
    """One activity instance, independent leases for host-defined operations."""
    def __init__(self, owner, key, instance, admitted, operations, *, clock=monotonic, ttl=15):
        if not 1 <= len(operations) <= 16:
            raise ValueError('Expected 1..16 operations')
        self._scopes = {
            scope: ActivityOwner(owner,key,instance,
                lambda seat,k,s=scope: admitted(seat,k,s), clock=clock,ttl=ttl,
                scope=scope,operation=operation)
            for scope,operation in operations.items()
        }
        refs = [op for op in operations.values() if isinstance(op,IntentAction)]
        if len({r.key for r in refs}) != len(refs) or len({r.number for r in refs}) != len(refs):
            raise ValueError('Duplicate Display action')
        if None in self._scopes:
            raise ValueError('Missing capability name')

    def __getitem__(self, scope):
        return self._scopes[scope]


class ActivityLink:
    """Local host bridge for one coordinator, endpoint and authority.

    Transport simulations disconnect by setting connected=False. No buffering.
    """
    def __init__(self, mesh, seat, authority):
        if mesh.owners.get(authority.key) != authority.owner:
            raise ValueError('Owner does not match registry')
        self.mesh, self.seat, self.authority = mesh, seat, authority
        self.binding = None
        self._token = object()
        self._retired_term = 0
        self.connected = True

    def join(self, *, consent):
        owner = self.authority
        self.mesh._expire()
        slot = self.seat.endpoint, owner.key
        if (not isinstance(owner, ParticipatingOwner) or consent is not True or not self.connected
                or not self.mesh._can(*slot) or owner.participate(self.seat, owner.key) is not True
                or (self.mesh.activities[owner.key].holder == self.seat.endpoint
                    and self.mesh.activities[owner.key].claim_token is not self._token)
                or any(k == owner.key and name == self.seat.endpoint
                       for (k, _), (name, _) in self.mesh._claims.items())
                or owner._members.get(self.seat, self) is not self
                or self.mesh._participants.get(slot, self) is not self):
            return False
        owner._members[self.seat] = self.mesh._participants[slot] = self
        offer = self.mesh.offers.get(owner.key)
        if offer and offer.target == self.seat.endpoint:
            del self.mesh.offers[owner.key]
        self.mesh._invalidate(self.seat.endpoint)
        return True

    def joined(self):
        owner = self.authority
        self.mesh._expire()
        if not isinstance(owner, ParticipatingOwner) or owner._members.get(self.seat) is not self:
            return False
        if (not self.connected or owner.participate(self.seat, owner.key) is not True
                or not self.mesh._can(self.seat.endpoint, owner.key)):
            self.leave()
            return False
        return True

    def leave(self):
        owner = self.authority
        if not isinstance(owner, ParticipatingOwner) or owner._members.get(self.seat) is not self:
            return False
        if owner.pending and self.seat in (owner.pending.source.seat, owner.pending.target):
            owner.pending = None
        binding = owner.current()
        if binding and binding.seat == self.seat and binding != owner._disconnected:
            self._retired_term = max(self._retired_term, binding.term)
            if self.connected:
                owner._set(None)
            else:
                owner._disconnected = binding
        del owner._members[self.seat], self.mesh._participants[self.seat.endpoint, owner.key]
        self.mesh._invalidate(self.seat.endpoint)
        if self.binding:
            binding, self.binding = self.binding, None
            self._retired_term = max(self._retired_term, binding.term)
            self.mesh.release(owner.key, self.seat.endpoint, claim_token=self._token)
        return True

    def move_execution(self, generation, sequence, destination, *, ready, consent):
        if (not self.joined() or not self.reconcile() or type(generation) is not int
                or self.mesh._versions.get(self.seat.endpoint) != generation
                or (self.authority.key, None) not in self.mesh._shown.get(self.seat.endpoint, {}).values()):
            return 'denied'
        return self.authority.move_execution(self.seat, self.binding, sequence, destination,
                                             ready=ready, consent=consent)

    def attach(self, binding, *, consent):
        if isinstance(self.authority, ParticipatingOwner) and (
                not self.joined() or not self.authority._holds(self.seat, binding)):
            return False
        if (not self.connected or not binding or binding.seat != self.seat or binding.term <= self._retired_term
                or self.authority.current() != binding or consent is not True):
            return False
        if self.binding == binding and self._held():
            return True
        if self.binding:
            self.reconcile()
            if binding.term <= self._retired_term:
                return False
        if self.mesh.held_by(self.authority.key, self.seat.endpoint, scope=self.authority.scope):
            return False
        if self.authority.scope is not None:
            operation = self.authority.operation
            self._token = CapabilityClaim(self.authority, binding.term,
                                          operation if isinstance(operation,IntentAction) else None)
        if not self.mesh.claim(self.seat.endpoint, self.authority.key, consent=consent,
                               claim_token=self._token,scope=self.authority.scope):
            self.authority.release(self.seat, binding)
            return False
        self.binding = binding
        return True

    def _held(self):
        return self.mesh.held_by(self.authority.key,self.seat.endpoint,
                                 claim_token=self._token,scope=self.authority.scope)

    def disconnect(self):
        self.connected = False
        self.leave()
        self.reconcile()

    def reconcile(self):
        if not self.binding:
            return False
        if (self.connected and (not isinstance(self.authority, ParticipatingOwner) or self.joined())
                and self.authority.current() == self.binding
                and self._held()):
            return True
        if not self.binding:
            return False
        self.mesh.release(self.authority.key, self.seat.endpoint, claim_token=self._token,scope=self.authority.scope)
        self._retired_term = self.binding.term
        self.binding = None
        return False

    def _resolved(self, generation, action_id, modality):
        if not self.reconcile():
            return False
        resolved = self.mesh.resolve(self.seat.endpoint, generation, action_id, modality,scope=self.authority.scope)
        return resolved == (self.authority.owner, self.authority.key)

    async def dispatch_invoke(self, invoke, *, generation, modality, sequence):
        """Decoded Display ActionInvoke on a host-authenticated, version-bound stream."""
        from .display_protocol import action_invoke_params

        if (invoke.params and invoke.HasField('params_json')) or action_invoke_params(invoke) != {}:
            return Result(Status.REJECTED,'This control accepts no dynamic parameters.')
        return await self.dispatch_intent(generation,invoke.action_id,modality,sequence)

    async def dispatch_intent(self, generation, action_id, modality, sequence):
        action = self.authority.operation
        binding = self.binding
        if (not isinstance(action,IntentAction) or action_id != action.number
                or not self._resolved(generation,action_id,modality)
                or not self.authority._consume(self.seat,binding,sequence)):
            return Result(Status.REJECTED,'Interaction unavailable.')

        def current():
            return (self.binding == binding and self.authority.sequence == sequence
                    and self._resolved(generation,action_id,modality))

        return await action.invoke(self.seat,current)

    def dispatch(self, generation, action_id, modality, sequence, effect=None):
        if not self._resolved(generation,action_id,modality):
            return 'denied'
        return self.authority.commit(self.seat, self.binding, sequence, effect)
