"""Small executable I5 media-owner trace model.

This is a Python reference fixture, not the I2 resolver or a playback adapter.
It makes owner identity distinct from encoder and output-destination bindings,
so transition traces can expose stale deltas and unconfirmed state.
"""

from __future__ import annotations

from dataclasses import dataclass, replace
from typing import Literal


@dataclass(frozen=True)
class Binding:
    identity: str
    generation: int

    def next(self, identity: str | None = None) -> "Binding":
        return Binding(self.identity if identity is None else identity, self.generation + 1)


@dataclass(frozen=True)
class Delta:
    delta_id: int
    owner_id: str
    owner_generation: int
    encoder_id: str
    encoder_generation: int
    destination_id: str
    destination_generation: int
    operation: str
    value: object


@dataclass(frozen=True)
class MediaOwnerState:
    owner: Binding
    encoder: Binding | None
    destination: Binding
    playing: bool | None
    feedback_available: bool
    confirmed_state: str
    confirmed_encoder: Binding
    confirmed_destination: Binding
    feedback_binding: tuple[Binding, Binding, Binding] | None = None
    pending: tuple[Delta, ...] = ()
    cancelled: tuple[int, ...] = ()
    effect_count: int = 0


@dataclass(frozen=True)
class Transition:
    accepted: tuple[int, ...] = ()
    cancelled: tuple[int, ...] = ()
    refused: str | None = None
    owner_receipt: str | None = None
    confirmed: bool = False
    feedback_bound: bool = False


class MediaOwnerTrace:
    """Deterministic owner/binding reducer used for I5 readiness vectors."""

    def __init__(
        self, *, owner_id: str, encoder_id: str, destination_id: str,
    ) -> None:
        if not all(isinstance(value, str) and value.strip() for value in (
            owner_id, encoder_id, destination_id,
        )):
            raise ValueError("media owner, encoder, and destination identities are required")
        self.state = MediaOwnerState(
            owner=Binding(owner_id, 1), encoder=Binding(encoder_id, 1),
            destination=Binding(destination_id, 1), playing=True,
            feedback_available=True, confirmed_state="playing",
            confirmed_encoder=Binding(encoder_id, 1),
            confirmed_destination=Binding(destination_id, 1),
            feedback_binding=(
                Binding(owner_id, 1), Binding(encoder_id, 1), Binding(destination_id, 1),
            ),
        )
        self._next_delta_id = 1

    def enqueue(self, operation: str, value: object) -> tuple[Delta | None, Transition]:
        state = self.state
        if state.encoder is None:
            return None, Transition(refused="encoder_unavailable")
        if (
            not state.feedback_available
            or state.feedback_binding != (state.owner, state.encoder, state.destination)
        ):
            return None, Transition(refused="required_owner_feedback_unavailable")
        delta = Delta(
            self._next_delta_id, state.owner.identity, state.owner.generation,
            state.encoder.identity, state.encoder.generation,
            state.destination.identity, state.destination.generation,
            operation, value,
        )
        self._next_delta_id += 1
        self.state = replace(state, pending=(*state.pending, delta))
        return delta, Transition(accepted=(delta.delta_id,))

    def replace_owner(self, owner_id: str) -> Transition:
        if not isinstance(owner_id, str) or not owner_id.strip():
            raise ValueError("playback owner identity is required")
        state = self.state
        cancelled = tuple(delta.delta_id for delta in state.pending)
        self.state = replace(
            state, owner=state.owner.next(owner_id), feedback_available=False,
            feedback_binding=None, playing=None, confirmed_state="unknown", pending=(),
            cancelled=(*state.cancelled, *cancelled),
        )
        return Transition(cancelled=cancelled)

    def bind_owner_feedback(
        self, *, owner_id: str, owner_generation: int,
        encoder_id: str, encoder_generation: int,
        destination_id: str, destination_generation: int,
    ) -> Transition:
        state = self.state
        generations = (owner_generation, encoder_generation, destination_generation)
        if (
            state.encoder is None
            or state.pending
            or any(not isinstance(value, int) or isinstance(value, bool) or value <= 0
                   for value in generations)
            or (owner_id, owner_generation) != (state.owner.identity, state.owner.generation)
            or (encoder_id, encoder_generation) != (state.encoder.identity, state.encoder.generation)
            or (destination_id, destination_generation) != (
                state.destination.identity, state.destination.generation,
            )
        ):
            return Transition(refused="stale_or_unbound_owner_feedback")
        if state.feedback_available and state.feedback_binding == (
            state.owner, state.encoder, state.destination,
        ):
            return Transition(refused="feedback_binding_already_current")
        binding = (state.owner, state.encoder, state.destination)
        self.state = replace(state, feedback_available=True, feedback_binding=binding)
        return Transition(feedback_bound=True)

    def remove_encoder(self, *, fallback_id: str | None = None) -> Transition:
        state = self.state
        old = state.encoder
        if old is None:
            return Transition(refused="encoder_already_unavailable")
        cancelled = tuple(
            delta.delta_id for delta in state.pending
            if delta.encoder_id == old.identity and delta.encoder_generation == old.generation
        )
        encoder = Binding(fallback_id, old.generation + 1) if fallback_id else None
        self.state = replace(
            state, encoder=encoder, feedback_available=False, feedback_binding=None,
            playing=None, confirmed_state="unknown",
            pending=tuple(delta for delta in state.pending if delta.delta_id not in cancelled),
            cancelled=(*state.cancelled, *cancelled),
        )
        # A fallback is a new binding. It is not confirmed until the bound
        # playback owner supplies a receipt for that exact generation.
        return Transition(cancelled=cancelled)

    def change_destination(self, destination_id: str) -> Transition:
        if not isinstance(destination_id, str) or not destination_id.strip():
            raise ValueError("audio destination identity is required")
        state = self.state
        cancelled = tuple(
            delta.delta_id for delta in state.pending
            if (delta.destination_id, delta.destination_generation) == (
                state.destination.identity, state.destination.generation,
            )
        )
        self.state = replace(
            state, destination=state.destination.next(destination_id),
            feedback_available=False, feedback_binding=None,
            playing=None, confirmed_state="unknown",
            pending=tuple(delta for delta in state.pending if delta.delta_id not in cancelled),
            cancelled=(*state.cancelled, *cancelled),
        )
        return Transition(cancelled=cancelled)

    def withdraw_feedback(self) -> Transition:
        state = self.state
        cancelled = tuple(delta.delta_id for delta in state.pending)
        self.state = replace(
            state, feedback_available=False, feedback_binding=None, pending=(),
            cancelled=(*state.cancelled, *cancelled),
        )
        return Transition(cancelled=cancelled)

    def owner_receipt(
        self, delta: Delta, *, owner_id: str, owner_generation: int,
        encoder_id: str, encoder_generation: int,
        destination_id: str, destination_generation: int,
        confirmed_state: Literal["playing", "paused", "stopped"],
    ) -> Transition:
        state = self.state
        if not isinstance(confirmed_state, str) or confirmed_state not in {
            "playing", "paused", "stopped",
        }:
            return Transition(refused="invalid_owner_receipt_state")
        generations = (owner_generation, encoder_generation, destination_generation)
        if any(not isinstance(value, int) or isinstance(value, bool) or value <= 0
               for value in generations):
            return Transition(refused="stale_or_unbound_owner_receipt")
        queued_delta = next((item for item in state.pending if item.delta_id == delta.delta_id), None)
        binding_matches = (
            state.feedback_available
            and state.feedback_binding == (state.owner, state.encoder, state.destination)
            and queued_delta == delta
            and state.encoder is not None
            and (delta.owner_id, delta.owner_generation) == (state.owner.identity, state.owner.generation)
            and (delta.encoder_id, delta.encoder_generation) == (
                state.encoder.identity, state.encoder.generation,
            )
            and (delta.destination_id, delta.destination_generation) == (
                state.destination.identity, state.destination.generation,
            )
        )
        if (
            not binding_matches
            or (owner_id, owner_generation) != (state.owner.identity, state.owner.generation)
            or state.encoder is None
            or (encoder_id, encoder_generation) != (state.encoder.identity, state.encoder.generation)
            or (destination_id, destination_generation) != (
                state.destination.identity, state.destination.generation,
            )
        ):
            return Transition(refused="stale_or_unbound_owner_receipt")
        self.state = replace(
            state,
            pending=tuple(item for item in state.pending if item.delta_id != delta.delta_id),
            confirmed_state=confirmed_state,
            confirmed_encoder=Binding(encoder_id, encoder_generation),
            confirmed_destination=Binding(destination_id, destination_generation),
            playing=confirmed_state == "playing",
            effect_count=state.effect_count + 1,
        )
        return Transition(owner_receipt=owner_id, confirmed=True)
