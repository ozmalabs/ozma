# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Optional OzmaQueue boundary for host-approved, read-only intent operations.

The host owns the reviewed plan and its results. Only opaque references cross
the durable boundary. No worker, recurring schedule or broker starts on import.
"""

from collections.abc import Callable
from contextvars import ContextVar
from dataclasses import dataclass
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

    def submit(self, step: UUID):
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
            self.channel, body, message_id=step.hex, expires_ns=record.expires_ns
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
