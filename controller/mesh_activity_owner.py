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

    def attach(self, binding, *, consent):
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
        self.reconcile()

    def reconcile(self):
        if not self.binding:
            return False
        if (self.connected and self.authority.current() == self.binding
                and self._held()):
            return True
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
