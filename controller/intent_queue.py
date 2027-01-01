# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Optional OzmaQueue boundary for host-approved, read-only intent operations.

The host owns the reviewed plan and its results. Only opaque references cross
the durable boundary. No worker, recurring schedule or broker starts on import.
"""

import sqlite3
from collections.abc import Callable, Mapping
from contextlib import closing
from contextvars import ContextVar
from dataclasses import dataclass
from graphlib import TopologicalSorter
from uuid import UUID


@dataclass(frozen=True)
class Binding:
    tenant: str
    principal: str
    capability: str
    resource: str
    version: str


@dataclass(frozen=True)
class ApprovedRead:
    # Mint one immutable identity per approved step, never per retry.
    step: UUID
    binding: Binding
    expires_ns: int
    prerequisites: tuple[UUID, ...] = ()


class IntentReads:
    """One operator-bound route. All callbacks are trusted host code.

    lookup must return the immutable approved record, or None on revocation.
    observed checks actual prerequisite evidence, including its freshness.
    read must be idempotent by step ID and retain results in host storage.
    """

    def __init__(
        self,
        queue,
        route_id: UUID,
        binding: Binding,
        *,
        lookup: Callable[[UUID], ApprovedRead | None],
        authorized: Callable[[ApprovedRead], bool],
        observed: Callable[[UUID], bool],
        read: Callable[[ApprovedRead], None],
    ):
        from ozma_sdk.ozmaqueue_actions import OzmaQueueActions

        self.queue = queue
        self.actions = OzmaQueueActions(queue)
        self.route = f"intent.read.{route_id.hex}"
        self.binding = binding
        self.lookup = lookup
        self.authorized = authorized
        self.observed = observed
        self.read = read
        self._executing = ContextVar("intent_read_step", default=None)
        self.generation = self.actions.bind(
            self.route,
            tenant=binding.tenant,
            principal=binding.principal,
            operation="intent.read",
            version=binding.version,
            package="ozma.intent",
            capability=binding.capability,
            resource=binding.resource,
            validator=self._valid,
            handler=self._handle,
        )
        self.channel = f"{self.route}.{self.generation}"

    def _ready(self, step: UUID) -> ApprovedRead | None:
        record = self.lookup(step)
        if (
            record is None
            or record.step != step
            or record.binding != self.binding
            or type(record.expires_ns) is not int
            or self.queue.clock() >= record.expires_ns
            or step in record.prerequisites
            or not self.authorized(record)
            or not all(self.observed(dep) for dep in record.prerequisites)
        ):
            return None
        return record

    def _valid(self, payload):
        if not isinstance(payload, str) or len(payload) != 32:
            return False
        try:
            step = UUID(hex=payload)
        except ValueError:
            return False
        return step.hex == payload and self._ready(step) is not None

    def _handle(self, payload):
        if payload != self._executing.get():
            return {"outcome": "withheld"}
        record = self._ready(UUID(hex=payload))
        if record is None:
            return {"outcome": "withheld"}
        self.read(record)
        return {"outcome": "read-returned"}

    def submit(self, step: UUID, *, db=None):
        record = self._ready(step)
        if record is None:
            raise PermissionError("Step unavailable or prerequisites unverified")
        body = self.actions.envelope(
            step.hex,
            self.route,
            step.hex,
            generation=self.generation,
            expires=record.expires_ns,
        )
        return self.queue.enqueue(
            self.channel, body, message_id=step.hex, expires_ns=record.expires_ns, db=db
        )

    def admit(self):
        return self.actions.admit(
            self.channel, route=self.route, generation=self.generation
        )

    def execute(self, step: UUID):
        if self._ready(step) is None:
            return None
        lease = self.actions.start(step.hex)
        if lease is None:
            return None
        if lease.route != self.route:
            raise PermissionError("Unexpected route")
        token = self._executing.set(step.hex)
        try:
            return self.actions.execute(lease)
        finally:
            self._executing.reset(token)


@dataclass(frozen=True)
class ReadProvider:
    route_id: UUID
    read: Callable[[ApprovedRead], None]


class ReadPlan:
    """Host-owned dependency graph. OzmaQueue owns all delivery and action state.

    The host must retain immutable, globally unique step records and provide
    a dedicated binding per route. Reconstruct this view from the same approved
    records after restart. The host selects the goal; no prompt is accepted.
    """

    def __init__(
        self,
        queue,
        goal: UUID,
        records: tuple[ApprovedRead, ...],
        providers: Mapping[Binding, ReadProvider],
        *,
        lookup: Callable[[UUID], ApprovedRead | None],
        authorized: Callable[[ApprovedRead], bool],
        observed: Callable[[UUID], bool],
    ):
        if not 1 <= len(records) <= 64:
            raise ValueError("Expected one to 64 approved steps")
        steps = {r.step: r for r in records}
        if goal not in steps or len(steps) != len(records):
            raise ValueError("Missing goal or duplicate step")
        owner = steps[goal].binding
        bindings = {r.binding for r in records}
        if not bindings <= providers.keys() or len(
            {providers[b].route_id for b in bindings}
        ) != len(bindings):
            raise ValueError("Missing or ambiguous provider")
        for record in records:
            deps = set(record.prerequisites)
            if len(deps) != len(record.prerequisites) or not deps <= steps.keys():
                raise ValueError("Missing or duplicate prerequisite")
            if (record.binding.tenant, record.binding.principal) != (
                owner.tenant,
                owner.principal,
            ):
                raise PermissionError("Mixed plan owners")
        order = tuple(
            TopologicalSorter({r.step: r.prerequisites for r in records}).static_order()
        )
        ancestors: dict[UUID, set[UUID]] = {}
        for step in order:
            deps = steps[step].prerequisites
            ancestors[step] = set(deps).union(*(ancestors[d] for d in deps))
        if len(ancestors[goal]) != len(records) - 1:
            raise ValueError("Unrelated steps in plan")

        def current(step):
            record = steps.get(step)
            return (
                record is not None
                and lookup(step) == record
                and type(record.expires_ns) is int
                and queue.clock() < record.expires_ns
                and authorized(record)
            )

        def permitted(record):
            # Recheck the whole approval and all upstream evidence at execution,
            # even when an intermediate result is still cached.
            return all(current(s) for s in order) and all(
                observed(s) for s in ancestors[record.step]
            )

        self._current = current
        self._goal = goal
        self._observed = observed
        self._steps = steps
        self._order = order
        self._queue = queue
        self._ancestors = ancestors
        self._check()
        self._routes = {
            b: IntentReads(
                queue,
                providers[b].route_id,
                b,
                lookup=steps.get,
                authorized=permitted,
                observed=observed,
                read=providers[b].read,
            )
            for b in bindings
        }
        # Admission claims the next message on a channel. Keep unrelated plans
        # off this plan's channel even when they share a provider binding.
        for route in self._routes.values():
            route.channel += f".{goal.hex}"

    def _check(self):
        if not all(self._current(s) for s in self._order):
            raise PermissionError("Plan expired, changed or revoked")

    def route(self, step: UUID) -> IntentReads:
        return self._routes[self._steps[step].binding]

    def complete(self) -> bool:
        """A completion claim requires fresh evidence for the full goal graph."""
        self._check()
        return self._observed(self._goal) and all(
            self._observed(step) for step in self._ancestors[self._goal]
        )

    def submit_ready(self) -> tuple[UUID, ...]:
        """Atomically offer the ready frontier; repeated offers are idempotent."""
        self._check()
        observed = {s for s in self._order if self._observed(s)}
        ready = tuple(
            s
            for s in self._order
            if s not in observed
            and self._ancestors[s] <= observed
            and self.route(s).actions.state(s.hex) is None
        )
        if ready:
            with closing(sqlite3.connect(self._queue.path)) as db, db:
                db.execute("BEGIN IMMEDIATE")
                for step in ready:
                    self.route(step).submit(step, db=db)
        return ready
