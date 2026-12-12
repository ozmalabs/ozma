"""Voice client for a deployment-bound linear playout and fixture adapter.

POST JSON to <endpoint>/<operation>; the adapter is scoped to one receiver and
viewer. No controller or Home Assistant credentials are forwarded. Operations:

* guide {channel, when:current|next} -> {title, basis:observed|scheduled}.
  Read the latest revision, including filler, inserts and overruns.
* channel {channel, owner} -> {ok:bool}. Join current linear output (including
  faux-channel slot offset); do not read or mutate the viewer's sequence cursor.
* resolve {query} -> {events:[{id,title,state,scheduled?,observable?}]}; stable
  fixture IDs, observed state live/upcoming/delayed/ended/cancelled/unknown.
* event {id} -> {ok:bool}; atomically verify still live and tune eligible feed.
* arm {id,owner,trigger,action} -> {ok:bool}. Durably register **only** on the
  active receiver session tagged owner, and reconcile current fixture state on
  registration (start during collection launch must not be missed). Episode
  transitions retain ownership; replacement playback invalidates it. Adapter
  must atomically compare ownership, consume the one-shot (id,owner), checkpoint
  without completion for on-demand, and pause and offer or tune. Duplicate or
  stale notifications have no effect. For observed triggers ignore guide time;
  for explicitly scheduled triggers track revisions. On cancellation or loss
  of observations notify the viewer rather than reporting kickoff. Return ok
  only when the watch is accepted; adapter owns monitoring beyond this call.
"""

from contextvars import ContextVar
from dataclasses import dataclass
from datetime import datetime
import re
from typing import Literal
from urllib.parse import urlsplit
from uuid import uuid4

import httpx
from pydantic import BaseModel, ConfigDict


class LiveConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")
    endpoint: str


class Event(BaseModel):
    id: str
    title: str
    state: Literal['live', 'upcoming', 'delayed', 'ended', 'cancelled', 'unknown']
    observable: bool = False
    scheduled: str | None = None


playback_owner: ContextVar[str | None] = ContextVar('playback_owner', default=None)


@dataclass
class Handoff:
    """Adapter-side reducer; load, advance, and commit effects under receiver lock.

    Inputs are the latest authoritative snapshot, not a notification payload.
    Persist `finished` and effects together (or use an idempotent outbox).
    """

    fixture: str
    owner: str
    trigger: Literal['observed', 'scheduled']
    action: Literal['tune', 'pause_offer']
    finished: bool = False

    def advance(self, *, active_owner: str | None, event: Event, now: datetime,
                on_demand: bool) -> tuple[str, ...]:
        if self.finished or event.id != self.fixture:
            return ()
        if active_owner != self.owner:
            self.finished = True
            return ()
        if event.state in {'cancelled', 'ended'} or (self.trigger == 'observed' and not event.observable):
            self.finished = True
            return ('notify_status',)
        if event.state != 'live':
            if self.trigger != 'scheduled' or not event.scheduled:
                return ()
            start = datetime.fromisoformat(event.scheduled)
            if start.tzinfo is None or now.tzinfo is None:
                raise ValueError('Guide times require a UTC offset')
            if now < start or event.state == 'delayed':
                return ()
        self.finished = True
        return ('checkpoint_unfinished', self.action) if on_demand else (self.action,)


async def _call(binding, operation, **payload):
    url = urlsplit(binding.endpoint)
    if (not url.hostname or url.username is not None or url.password is not None or url.query or url.fragment
            or not (url.scheme == 'https' or (url.scheme == 'http' and url.hostname in {'localhost', '127.0.0.1', '::1'}))):
        raise ValueError('Invalid live endpoint')
    async with httpx.AsyncClient(trust_env=False, timeout=5) as client:
        response = await client.post(binding.endpoint.rstrip('/') + '/' + operation, json=payload)
        response.raise_for_status()
        data = response.json()
        if not isinstance(data, dict):
            raise ValueError('Invalid live response')
        return data


async def _play_collection(collection, config, token, owner):
    from .voice_sequences import active_intent, handle_sequence

    reset = playback_owner.set(owner)
    try:
        reply = await handle_sequence('play ' + collection, config, token)
        if not getattr(config, 'sequences', None) or not getattr(config, 'jellyfin', None):
            return None
        intent = active_intent(config)
        return reply if intent and intent['occurrence'] == owner and intent['evidence'] == 'playback-confirmed' else None
    finally:
        playback_owner.reset(reset)


async def _event(binding, query, filler, scheduled, tune, config, token):
    data = await _call(binding, 'resolve', query=query)
    events = {e.id: e for e in (Event.model_validate(row) for row in data['events'])}
    if not events:
        return 'I could not identify that event.'
    if len(events) > 1:
        return 'Which event: ' + ', '.join(e.title for e in events.values()) + '?'
    event = next(iter(events.values()))
    if event.state == 'live':
        if filler and not tune:
            return f'{event.title} is already live. Would you like to watch it?'
        result = await _call(binding, 'event', id=event.id)
        return f'Tuned to {event.title}.' if result.get('ok') is True else 'No qualified live feed is available.'
    if event.state in {'ended', 'cancelled'} or not filler:
        timing = f' Scheduled start: {event.scheduled}.' if event.scheduled else ''
        return f'{event.title}: {event.state}.{timing}'
    if scheduled and not event.scheduled:
        return 'There is no scheduled start time available.'
    if not scheduled and not event.observable:
        if event.scheduled:
            return f'I only have guide time ({event.scheduled}). Say “play {filler} until the scheduled start of {query}” to use it.'
        return 'No start observation or scheduled time is available.'
    owner = uuid4().hex
    if filler.casefold().endswith(' channel'):
        result = await _call(binding, 'channel', channel=filler[:-8], owner=owner)
        if result.get('ok') is not True:
            return 'I could not tune that channel.'
        reply = f'Tuned to {filler}.'
    else:
        reply = await _play_collection(filler, config, token, owner)
        if reply is None:
            return f'I could not play {filler}.'
    sequence = not filler.casefold().endswith(' channel') and getattr(config, 'sequences', None)
    if sequence:
        from .voice_sequences import record_handoff
        if not record_handoff(config, owner, fixture=event.id, fixture_title=event.title,
                              trigger='scheduled' if scheduled else 'observed',
                              continuation='tune' if tune else 'pause_offer', handoff='unconfirmed'):
            return f'{reply} The active playback intent changed before the handoff.'
    result = await _call(binding, 'arm', id=event.id, owner=owner,
                         trigger='scheduled' if scheduled else 'observed', action='tune' if tune else 'pause_offer')
    if result.get('ok') is not True:
        return f'{reply} I could not confirm a handoff on that playback session.'
    if sequence:
        record_handoff(config, owner, handoff='accepted')
    boundary = 'revised guide time' if scheduled else 'observed start'
    return f'{reply} I’ll {"switch to the event" if tune else "pause and offer the event"} at its {boundary}.'


async def handle_live(text, config, token) -> str | None:
    """Return None for other intents or if no live adapter is bound."""
    binding = getattr(config, 'live_media', None) or getattr(config, 'live', None)
    if binding is None:
        return None
    text = text.strip().rstrip('?.!')
    if text.casefold() in {'what are we waiting for', 'what am i waiting for'} and getattr(config, 'sequences', None) and getattr(config, 'jellyfin', None):
        from .voice_sequences import active_intent
        tracked = active_intent(config)
        if tracked and tracked.get('fixture_title'):
            boundary = 'observed start' if tracked['trigger'] == 'observed' else 'scheduled start'
            return (f"The last recorded plan was to play {tracked['collection']} until the {boundary} of "
                    f"{tracked['fixture_title']}. Handoff registration: {tracked['handoff']}. "
                    "I haven't checked the current event status.")
    compound = re.fullmatch(r'(?:play|put on) (.+?) until (?:(?:the scheduled start of (.+?))|(.+?) starts)(,? then (?:watch it|switch to it))?', text, re.I)
    guide = re.fullmatch(r"(?:what is|what's) (on next|next|on now|on)(?: on)? (.+?)(?: channel)?", text, re.I)
    channel = re.fullmatch(r'(?:tune to|watch|play|put on) (.+?) channel', text, re.I)
    event = re.fullmatch(r'(?:watch|play|put on) (?:event (.+)|(the game|the match))', text, re.I)
    try:
        if compound:
            filler, guide_event, observed_event, continuation = compound.groups()
            return await _event(binding, guide_event or observed_event, filler, bool(guide_event), bool(continuation), config, token)
        if guide:
            when = 'next' if 'next' in guide[1].lower() else 'current'
            data = await _call(binding, 'guide', channel=guide[2], when=when)
            basis = data['basis']
            if basis not in {'scheduled', 'observed'} or not isinstance(data['title'], str):
                raise ValueError('Invalid guide response')
            return f'{data["title"]} ({basis}).'
        if channel:
            data = await _call(binding, 'channel', channel=channel[1], owner=uuid4().hex)
            return f'Tuned to {channel[1]}.' if data.get('ok') is True else 'I could not tune that channel.'
        if event:
            return await _event(binding, event[1] or event[2], None, False, True, config, token)
    except (httpx.HTTPError, ValueError, KeyError, TypeError, TimeoutError):
        return 'I could not confirm the request with the live provider.'
    return None
