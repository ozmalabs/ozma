"""Serialized, in-memory appliance voice fixture. No provider or wire changes.

The host supplies trusted occurrence IDs shared across listeners (never inferred
from text), one closed batch per occurrence, and current audience-scoped routes.
The timer owner must check authority and journal by occurrence on every call.
"""

from collections import Counter
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from time import monotonic
from typing import Literal

from controller import voice_intent
from controller.voice_conversation import SimpleConversation


@dataclass(frozen=True)
class Route:
    room: str
    audience: str
    expires: float
    visible: tuple[str, ...] = ()  # stable owner timer IDs
    capture: bool = False  # includes current consent, focus and mute policy
    speak: bool = False
    quiet: bool = False
    priority: int = 0  # higher is preferred; ties require explicit selection


@dataclass
class _Turn:
    audience: str
    expires: float
    state: str
    responder: str = ''
    timer: str = ''
    room: str = ''
    options: tuple[str, ...] = ()
    delivered: bool = False
    pending_repair: str = ''


Effect = Literal['applied', 'denied', 'unknown', 'absent']
PHRASES = {'extend': ('extend it here',), 'stop': ('stop talking',),
           'cancel': ('cancel', 'never mind'), 'other': ('the other room',)}


class ApplianceVoice:
    def __init__(self, routes: Mapping[str, Route], *,
                 extend: Callable[[str, str, str], Effect],
                 lookup: Callable[[str], Effect], conversation: SimpleConversation,
                 audience: str,
                 clock: Callable[[], float] = monotonic):
        self.routes = routes
        self.extend = extend
        self.lookup = lookup
        self.conversation = conversation
        self.audience = audience
        self.clock = clock
        self.metrics = Counter(duplicates=0, repair_turns=0)
        self.stop_ms: list[float] = []
        self._turns: dict[str, _Turn] = {}

    def _allowed(self, name, audience, *, listen=False, speak=False):
        route = self.routes.get(name)
        return bool(route and audience and route.audience == audience == self.audience
                    and self.clock() < route.expires and (not listen or route.capture)
                    and (not speak or (route.speak and not route.quiet)))

    async def hear(self, occurrence: str, hearings: Sequence[tuple[str, str]],
                   audience: str, *, reply_to: str | None = None) -> str:
        """Decide without extending. Use a fresh occurrence for a spoken repair."""
        if not occurrence:
            raise ValueError('missing occurrence')
        if not audience or audience != self.audience:
            return 'denied'
        if occurrence in self._turns:
            self.metrics['duplicates'] += 1
            return 'duplicate'
        now = self.clock()
        turn = self._turns[occurrence] = _Turn(audience, now + 30, 'denied')
        heard = [(name, await voice_intent.resolve(text, PHRASES))
                 for name, text in hearings if self._allowed(name, audience, listen=True)]
        if not heard:
            return turn.state
        intents = {intent for _, intent in heard}
        if len(intents) != 1 or None in intents:
            turn.state = 'clarify' if len(intents) > 1 else 'unsupported'
            return turn.state
        self.metrics['duplicates'] += len(heard) - 1
        intent = intents.pop()
        if intent == 'stop':
            turn.state = self.conversation.request('stop talking').kind
            if turn.state == 'stopped':
                self.stop_ms.append((self.clock() - now) * 1000)
            return turn.state
        if intent in ('cancel', 'other'):
            original = self._turns.get(reply_to)
            if (original and original is not turn and original.audience == audience
                    and now < original.expires):
                self.metrics['repair_turns'] += 1
                turn.state = self._repair(original, intent)
            return turn.state
        if reply_to is not None:
            return turn.state
        eligible = {name for name, _ in heard if self._allowed(name, audience, speak=True)}
        if not eligible:
            return turn.state
        best = max(self.routes[n].priority for n in eligible)
        turn.options = tuple(sorted(n for n in eligible if self.routes[n].priority == best))
        if len(turn.options) != 1:
            turn.state = 'which terminal?'
            return turn.state
        return self._bind(turn, turn.options[0])

    def _bind(self, turn, name):
        route = self.routes[name]
        turn.responder, turn.room = name, route.room
        turn.options = route.visible
        if len(turn.options) == 1:
            turn.timer, = turn.options
            turn.state = 'ready'
        else:
            turn.state = 'which timer?' if turn.options else 'unavailable'
        return turn.state

    def choose(self, occurrence: str, audience: str, choice: str) -> str:
        """Trusted, scoped answer to a terminal/timer question."""
        t = self._turns[occurrence]
        if audience != t.audience or choice not in t.options or self.clock() >= t.expires:
            return 'denied'
        if t.state in ('which terminal?', 'which room?'):
            if (not self._allowed(choice, audience, listen=True, speak=True)
                    or (t.state == 'which room?' and self.routes[choice].room == t.room)):
                return 'denied'
            self.metrics['repair_turns'] += 1
            return self._bind(t, choice)
        if t.state == 'which timer?':
            self.metrics['repair_turns'] += 1
            t.timer, t.state = choice, 'ready'
            return t.state
        return 'denied'

    def _repair(self, t, intent):
        if t.state == 'unknown':
            if t.pending_repair != 'cancel':
                t.pending_repair = intent
            return 'reconcile'
        if t.state == 'applied':
            return 'already applied'  # no implicit undo or second extension
        if t.state not in ('ready', 'which terminal?', 'which room?', 'which timer?'):
            return 'denied'
        if intent == 'cancel':
            t.state = 'cancelled'
        elif t.room:
            t.options = tuple(n for n, r in self.routes.items() if r.room != t.room
                              and self._allowed(n, t.audience, listen=True, speak=True))
            t.state = 'which room?' if t.options else 'unavailable'
        else:
            return 'clarify'
        return t.state

    def dispatch(self, occurrence: str) -> str:
        t = self._turns[occurrence]
        if t.state != 'ready':
            return t.state
        if (self.clock() >= t.expires or
                not self._allowed(t.responder, t.audience, listen=True, speak=True) or
                self.routes[t.responder].room != t.room or
                t.timer not in self.routes[t.responder].visible):
            t.state = 'denied'
            return t.state
        t.state = 'unknown'
        try:
            result = self.extend(occurrence, t.timer, t.responder)
        except (TimeoutError, ConnectionError):
            return t.state
        if result in ('applied', 'denied'):
            t.state = result
        return t.state

    def reconcile(self, occurrence: str) -> str:
        t = self._turns[occurrence]
        if t.state == 'unknown':
            result = self.lookup(occurrence)
            if result in ('applied', 'denied', 'absent'):
                t.state = 'ready' if result == 'absent' else result
                if t.pending_repair and t.state == 'ready':
                    self._repair(t, t.pending_repair)
                t.pending_repair = ''
        return t.state

    def report(self, journal: Sequence[tuple[str, str]]) -> dict:
        """Compare applied (occurrence, timer) rows from this run with decisions."""
        expected = Counter((key, t.timer) for key, t in self._turns.items()
                           if t.state == 'applied')
        return {**self.metrics, 'wrong_effects': sum((Counter(journal) - expected).values()),
                'stop_ms': list(self.stop_ms)}

    def deliver(self, occurrence: str, emit: Callable[[str, str], None]) -> str:
        """Consume one reply even when suppressed. Never queue for a later audience."""
        t = self._turns[occurrence]
        if t.delivered or t.state not in ('applied', 'expiry'):
            return 'skipped'
        t.delivered = True
        if (self.clock() >= t.expires or not self._allowed(t.responder, t.audience, speak=True)
                or self.routes[t.responder].room != t.room):
            return 'withheld'
        emit(t.responder, t.state)
        return 'sent'

    def expiry(self, occurrence: str, speaker: str, audience: str, expires: float,
               emit: Callable[[str, str], None]) -> str:
        """Owner-selected speaker-only route; expires is an absolute deadline."""
        if (not occurrence or occurrence in self._turns or speaker not in self.routes
                or audience != self.audience):
            return 'skipped'
        self._turns[occurrence] = _Turn(audience, expires, 'expiry', speaker,
                                       room=self.routes[speaker].room)
        return self.deliver(occurrence, emit)
