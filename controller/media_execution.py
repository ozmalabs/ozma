"""One host registration per confirmed interaction, on one event loop.

Only the four MediaChoices handles and (for seek) whole seconds come from
the viewer. The host supplies the displayed session, live observation reader,
grant checks and ticket issuer. Session IDs identify receiver ownership epochs
across item changes; Kodi player numbers alone are reusable. Never reconstruct
an action to retry an uncertain dispatch.
"""
from __future__ import annotations

from collections.abc import Awaitable, Callable
from copy import copy
from dataclasses import dataclass
from datetime import datetime, timezone
from urllib.parse import quote

from .delivery_offers import OfferReadiness, OfferRequest
from .intent_fulfillment import Declaration, Operation, Result, Status
from .media_choices import MediaChoiceSelection, MediaChoices
from .media_router import MediaRouter
from .media_display import CHOICE_SCHEMA, decode_choices
from .mesh_intent import IntentAction
from .ozma_media import MediaId


def _operation(name):
    return Operation(contract='ozma.media', revision='1', name=name)


TRACKS, EDITION, SEEK = map(_operation, ('tracks', 'edition', 'seek'))
_DENIED = Result(Status.REJECTED, 'Playback request unavailable.')
_UNKNOWN = Result(Status.UNKNOWN, 'Playback change unconfirmed. Check the receiver.')


@dataclass(frozen=True, repr=False)
class PlaybackIdentity:
    offer_id: str
    provider: str
    item_id: str
    revision: str
    edition_id: str
    rendition_id: str

    @classmethod
    def from_choice(cls, choice: MediaChoiceSelection):
        offer = choice.selection.offer
        return cls(offer.offer_id, offer.provider, offer.provider_item_id,
                   offer.source_revision, offer.edition_id, offer.rendition_id)


@dataclass(frozen=True, repr=False)
class Observation:
    """Fresh host read, with revision-matched (track ID, Kodi index) pairs.

    sequence increases on each independent sample. None for subtitles means
    confirmed off. Return no observation for ambiguous or unavailable state.
    """
    session: str
    player: int
    sequence: int
    identity: PlaybackIdentity
    duration: int
    position: int
    audio: str | None
    subtitle: str | None
    audio_streams: tuple[tuple[str, int], ...] = ()
    subtitle_streams: tuple[tuple[str, int], ...] = ()

    def __post_init__(self):
        if (type(self.session) is not str or not self.session.strip()
                or not isinstance(self.identity, PlaybackIdentity)
                or any(type(n) is not int or n < 0 for n in
                       (self.player, self.sequence, self.duration, self.position))
                or not self.duration or self.position > self.duration):
            raise ValueError('Invalid playback observation')
        for streams, active in ((self.audio_streams, self.audio),
                                (self.subtitle_streams, self.subtitle)):
            if (any(type(k) is not str or not k or type(i) is not int or i < 0
                    for k, i in streams) or len(dict(streams)) != len(streams)
                    or len({i for _, i in streams}) != len(streams)
                    or (active is not None and active not in dict(streams))):
                raise ValueError('Ambiguous playback tracks')


class MediaExecution(IntentAction):
    """Static Intent UI action. Bind the seat and declaration at registration.

    permitted must check the current principal, session, receiver and operation
    grant. observe reads the bound receiver without taking requested values.
    ticket issues a short-lived controller content cookie only for EDITION.
    """
    def __init__(self, ref, intents, declaration: Declaration, *, seat, granted, permitted,
                 choices: MediaChoices, subject: MediaId, request: OfferRequest, payload: dict,
                 router: MediaRouter, displayed: Observation,
                 observe: Callable[[], Awaitable[Observation | None]],
                 position_seconds: int | None = None,
                 ticket: Callable[[MediaChoiceSelection], Awaitable[str]] | None = None,
                 clock=lambda: datetime.now(timezone.utc)):
        op = declaration.operation
        if (op not in (TRACKS, EDITION, SEEK) or declaration.provider != 'kodi'
                or declaration.scope != request.principal_scope
                or declaration.subject != request.work_id or declaration.outcome != op.name
                or declaration.evidence != 'provider_readback' or not declaration.destination
                or not router.resolve_target(declaration.destination)[0]
                or not ref.get('permissions') or type(payload) is not dict
                or not isinstance(displayed, Observation)):
            raise ValueError('Invalid playback binding')
        if op == SEEK:
            if type(position_seconds) is not int or not 0 <= position_seconds <= displayed.duration:
                raise ValueError('Invalid seek')
        elif position_seconds is not None:
            raise ValueError('Unexpected seek')
        if op == EDITION and not callable(ticket):
            raise ValueError('Missing content issuer')
        super().__init__(ref, intents, [declaration], {}, granted=granted, permitted=permitted)
        self._seat, self._declaration = seat, declaration
        self._displayed, self._observe = displayed, observe
        self._router, self._ticket, self._position = router, ticket, position_seconds
        handles = payload.copy()
        self._payload = handles
        self._select = lambda: choices.submit(declaration.scope, subject, request, handles, at=clock())
        self._choice = self._select()
        if not self._choice or self._choice.selection.readiness != OfferReadiness.ready:
            raise ValueError('Unavailable choice')
        self._target = PlaybackIdentity.from_choice(self._choice)
        if op != EDITION and self._target != displayed.identity:
            raise ValueError('Playback identity changed')
        self._used = False
        self._last_sample = displayed
        self._continuity_lost = False
        self.readback: Observation | None = None

    def definition(self):
        action = super().definition()
        if self._declaration.operation in (TRACKS, EDITION):
            action['params_schema'] = CHOICE_SCHEMA.copy()
        elif self._declaration.operation == SEEK:
            action['params_schema'] = {'seek': 'uint'}
        return action

    def matches_request(self, operation, payload):
        expected = {'seek': self._position} if operation == SEEK else self._payload
        return self._declaration.operation == operation and payload == expected

    async def dispatch_choices(self, invoke, *, seat, current):
        """Consume only the exact choice the trusted host bound for this request.

        The stream host authenticates the seat and consumes the input sequence
        before constructing this one-shot action. No operation comes from JSON.
        """
        if self._declaration.operation not in (TRACKS, EDITION):
            return _DENIED
        payload = decode_choices(invoke,self.number)
        if payload is None or payload != self._payload:
            return _DENIED
        return await self.invoke(seat,current)

    def _admitted(self, seat, current):
        return (seat == self._seat and current() is True and self.allowed(seat)
                and self.permitted(seat, self._declaration) is True and self._select() == self._choice)

    async def reconcile(self, seat, current):
        """Read current state only. This cannot establish which request caused it."""
        if (not self._used or self._continuity_lost or self.readback is not None
                or not self._admitted(seat, current)):
            return None
        state = await self._observe()
        last = self._last_sample
        if (not isinstance(state, Observation) or state.sequence <= last.sequence
                or state.session != self._displayed.session or state.identity != self._target
                or (last.identity == state.identity and
                    (last.player != state.player or last.duration != state.duration))
                or not self._admitted(seat, current)):
            return None
        self._last_sample = state
        return state

    async def invoke(self, seat, current):
        if self._used or seat != self._seat:
            return _DENIED
        self._used = True
        declaration = self._declaration

        def admitted():
            return self._admitted(seat, current)

        async def send(item):
            if item != declaration or not admitted():
                return _DENIED
            return await self._execute(admitted)

        bound = copy(self)
        bound.handlers = {declaration.operation: send}
        try:
            return await IntentAction.invoke(bound, seat, lambda: current() is True)
        except Exception:
            return _DENIED

    async def _execute(self, admitted):
        previous = self._displayed
        op = self._declaration.operation
        router, target = self._router, self._target
        destination = self._declaration.destination
        origin = router.config.receiver_content_origin.rstrip('/')
        url = f"{origin}/api/v1/media/offers/{quote(target.offer_id, safe='')}/content"

        async def sample(identity, *, opened=False):
            nonlocal previous
            state = await self._observe()
            if (not isinstance(state, Observation) or state.sequence <= previous.sequence
                    or state.session != previous.session or state.identity != identity
                    or (not opened and (state.player != previous.player or state.duration != previous.duration))
                    or not admitted()):
                self._continuity_lost = isinstance(state, Observation)
                return False
            previous = state
            self._last_sample = state
            return True

        if not await sample(previous.identity):
            return _DENIED
        if op == SEEK:
            if not origin:
                return _DENIED

            async def before_seek(player):
                return player == previous.player and await sample(target)

            result = await router.control('seek', target=destination, position_seconds=self._position,
                                          offer_id=target.offer_id, expected_content_url=url,
                                          before_seek=before_seek)
            if (result.get('ok') is not True or not await sample(target)
                    or abs(previous.position - self._position) > 2):
                return _UNKNOWN
        else:
            if op == EDITION:
                cookie = await self._ticket(self._choice)
                if type(cookie) is not str or not cookie or not admitted():
                    return _DENIED

                async def before_open():
                    return await sample(self._displayed.identity)

                result = await router.play_granted_content(url, cookie, target.offer_id,
                                                           target=destination, before_open=before_open)
                if result.get('ok') is not True or not await sample(target, opened=True):
                    return _UNKNOWN

            audio, subtitle = self._choice.audio_track_id, self._choice.subtitle_track_id
            if ((audio is not None and audio not in dict(previous.audio_streams))
                    or (subtitle is not None and subtitle not in dict(previous.subtitle_streams))):
                return _UNKNOWN if op == EDITION else _DENIED
            if audio is not None and previous.audio != audio:
                await router.set_audio_stream(previous.player, dict(previous.audio_streams)[audio])
                if not await sample(target) or previous.audio != audio:
                    return _UNKNOWN
            if previous.subtitle != subtitle:
                stream = None if subtitle is None else dict(previous.subtitle_streams)[subtitle]
                await router.set_subtitle(previous.player, stream)
                if not await sample(target):
                    return _UNKNOWN
            if previous.subtitle != subtitle or (audio is not None and previous.audio != audio):
                return _UNKNOWN
        self.readback = previous
        return Result(Status.FULFILLED, 'Playback confirmed by receiver.')
