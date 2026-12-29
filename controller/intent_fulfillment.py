"""Resolve scoped intent contributions independently of the interpreter."""

from __future__ import annotations

import asyncio
from collections.abc import Awaitable, Callable, Iterable, Mapping
from dataclasses import dataclass
from enum import StrEnum
from time import monotonic
from uuid import uuid4

import httpx
from pydantic import BaseModel, ConfigDict, Field
from yarl import URL


class Operation(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)
    contract: str = Field(min_length=1)
    revision: str = Field(min_length=1)
    name: str = Field(min_length=1)


class Declaration(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)
    scope: str = Field(min_length=1)
    id: str = Field(min_length=1)
    provider: str = Field(min_length=1)
    revision: str = Field(min_length=1)
    outcome: str = Field(min_length=1)
    subject: str = Field(min_length=1)
    operation: Operation
    evidence: str = Field(min_length=1)
    destination: str | None = Field(default=None, min_length=1)


class Intent(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)
    scope: str = Field(min_length=1)
    outcome: str = Field(min_length=1)
    subject: str = Field(min_length=1)
    evidence: str = Field(min_length=1)
    destination: str | None = None
    source: str | None = None


class IntentPhrase(BaseModel):
    model_config = ConfigDict(extra="forbid")
    intent: Intent
    phrases: list[str] = Field(min_length=1)


class Status(StrEnum):
    NOT_FOUND = "not_found"
    UNAVAILABLE = "unavailable"
    REJECTED = "rejected"
    LAUNCHED = "launched"
    UNKNOWN = "unknown"
    FULFILLED = "fulfilled"


@dataclass(frozen=True)
class Result:
    status: Status
    message: str


class PlannerOffer(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)
    scope: str = Field(min_length=1)
    id: str = Field(min_length=1)
    operation: Operation
    outcomes: tuple[str, ...] = Field(min_length=1)
    timeout: float = Field(default=2, gt=0, le=30)


@dataclass(frozen=True)
class PlanningRequest:
    occurrence: str
    intent: Intent
    candidates: tuple[Declaration, ...]


@dataclass(frozen=True)
class Proposal:
    occurrence: str
    bindings: tuple[tuple[str, str], ...]
    valid_for: float = 5


Planner = Callable[[PlanningRequest], Awaitable[Proposal]]
PlannerPermit = Callable[[PlannerOffer, Declaration], bool]


async def declared_order(request: PlanningRequest) -> Proposal:
    return Proposal(request.occurrence, tuple((item.id, item.revision) for item in request.candidates))


async def provider_order(request: PlanningRequest) -> Proposal:
    ordered = sorted(request.candidates, key=lambda item: (item.provider, item.id))
    return Proposal(request.occurrence, tuple((item.id, item.revision) for item in ordered))


def bind_http_planner(endpoint: str) -> Planner:
    """Bind a trusted deployment endpoint to the local planner JSON contract."""
    url = URL(endpoint)
    if (
        not url.host or url.user is not None or url.query_string or url.fragment
        or (url.scheme != "https" and not (url.scheme == "http" and url.host in {"127.0.0.1", "::1", "localhost"}))
    ):
        raise ValueError("Planner endpoint must use HTTPS or loopback HTTP.")

    async def propose(request: PlanningRequest) -> Proposal:
        payload = {
            "occurrence": request.occurrence,
            "intent": request.intent.model_dump(exclude_none=True),
            "candidates": [item.model_dump(exclude_none=True) for item in request.candidates],
        }
        try:
            async with httpx.AsyncClient(trust_env=False) as client:
                async with client.stream("POST", str(url), json=payload) as response:
                    response.raise_for_status()
                    body = bytearray()
                    async for chunk in response.aiter_bytes():
                        body.extend(chunk)
                        if len(body) > 65536:
                            raise ValueError("Planner response exceeds the size limit.")
            reply = ProposalResponse.model_validate_json(body)
        except httpx.HTTPError as exc:
            raise OSError("Planner endpoint unavailable") from exc
        return Proposal(reply.occurrence, reply.bindings, reply.valid_for)

    return propose


class ProposalResponse(BaseModel):
    model_config = ConfigDict(extra="forbid")
    occurrence: str
    bindings: tuple[tuple[str, str], ...] = Field(min_length=1, max_length=1000)
    valid_for: float = Field(gt=0, le=60)


def eligible_declarations(intent, declarations, handlers, permitted):
    """Side-effect-free candidate projection shared by preview and execution."""
    return tuple(item for item in declarations if (
        item.scope == intent.scope and item.outcome == intent.outcome
        and item.subject == intent.subject and item.evidence == intent.evidence
        and (intent.source is None or item.provider.casefold() == intent.source.casefold())
        and (intent.destination is None or item.destination == intent.destination)
        and item.operation in handlers and permitted(item)
    ))


async def fulfill(
    intent: Intent,
    declarations: Iterable[Declaration],
    handlers: Mapping[Operation, Callable[[Declaration], Awaitable[Result]]],
    *,
    permitted: Callable[[Declaration], bool],
    planners: Iterable[PlannerOffer] | None = None,
    planner_handlers: Mapping[Operation, Planner] | None = None,
    planner_permitted: PlannerPermit | None = None,
) -> Result:
    """Plan over an admitted projection; recheck each proposed binding before invoking it."""
    candidates = eligible_declarations(intent, declarations, handlers, permitted)
    if not candidates:
        return Result(Status.NOT_FOUND, "I couldn't find an eligible way to fulfill that request.")
    lookup = {(item.id, item.revision): item for item in candidates}
    if len(lookup) != len(candidates):
        return Result(Status.REJECTED, "The fulfillment registrations have conflicting identities.")
    occurrence = uuid4().hex
    proposal = None
    if planners is None or len(candidates) == 1:
        proposal = await declared_order(PlanningRequest(occurrence, intent, candidates))
        deadline = monotonic() + proposal.valid_for
    else:
        for offer in planners:
            planner = (planner_handlers or {}).get(offer.operation)
            if offer.scope != intent.scope or intent.outcome not in offer.outcomes or planner is None:
                continue
            if planner_permitted is None:
                continue
            projection = tuple(item for item in candidates if planner_permitted(offer, item))
            if not projection:
                continue
            started = monotonic()
            try:
                async with asyncio.timeout(offer.timeout):
                    proposed = await planner(PlanningRequest(occurrence, intent, projection))
            except (TimeoutError, OSError, ValueError, RuntimeError):
                continue
            permitted_keys = {(item.id, item.revision) for item in projection}
            if (
                not isinstance(proposed, Proposal) or proposed.occurrence != occurrence
                or not 0 < proposed.valid_for <= 60 or monotonic() >= started + proposed.valid_for
                or not proposed.bindings or len(set(proposed.bindings)) != len(proposed.bindings)
                or any(key not in permitted_keys for key in proposed.bindings)
            ):
                continue
            proposal, deadline = proposed, started + proposed.valid_for
            break
    if proposal is None:
        return Result(Status.UNAVAILABLE, "I couldn't obtain a valid plan for that request.")

    result = Result(Status.UNAVAILABLE, "No planned binding is currently allowed.")
    for key in proposal.bindings:
        declaration = lookup[key]
        if monotonic() >= deadline:
            return Result(Status.UNAVAILABLE, "The proposed plan expired before it could be used.")
        if not permitted(declaration):
            continue
        result = await handlers[declaration.operation](declaration)
        if result.status not in (Status.NOT_FOUND, Status.UNAVAILABLE):
            return result
    return result
