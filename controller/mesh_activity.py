"""Single-authority HCI state machine. Host supplies authenticated facts, never remote commands."""
from dataclasses import dataclass, replace
from time import monotonic
from math import isfinite
from secrets import token_hex

from .mesh_hci import build_surface, project
from .ozma_media import MediaId


@dataclass(frozen=True)
class SeekableMedia:
    """Owner observation in whole seconds. For progress-tolerant gestures the
    owner must issue a fresh epoch on every discontinuity (including forward
    seeks and restarts). Never derive it from a client or from media identity.
    """
    identity: MediaId
    position: int
    duration: int
    timeline_epoch: int | None = None

    def __post_init__(self):
        if (not isinstance(self.identity, MediaId) or type(self.position) is not int
                or type(self.duration) is not int or not 0 < self.duration <= 0xffffffff
                or not 0 <= self.position <= self.duration
                or (self.timeline_epoch is not None and
                    (type(self.timeline_epoch) is not int or self.timeline_epoch <= 0))):
            raise ValueError('Invalid media timeline')


@dataclass(frozen=True)
class Endpoint:
    role: str
    audience: str
    visibility: str
    read: frozenset[str]
    control: frozenset[str]
    inputs: frozenset[str]
    notify: frozenset[str] = frozenset()
    occupied: bool | None = None
    online: bool = True
    # Explicit (activity, capability, input modality) grants for composed controls.
    capabilities: frozenset[tuple[str, str, str]] = frozenset()
    reduced_motion: bool = False
    allow_feature: bool = True
    artwork: bool = True


@dataclass(frozen=True)
class Activity:
    owner: str
    revision: int
    detail: str
    expires: float
    private: bool
    presentation_id: str  # Opaque for one live incarnation; never used to resolve input.
    holder: str | None = None
    claim_token: object | None = None
    level: int | None = None
    duration: int | None = None  # Timer seconds; level is percent remaining.
    media: SeekableMedia | None = None
    progress_since: int | None = None  # First revision of uninterrupted owner progress.


@dataclass(frozen=True)
class Offer:
    key: str
    source: str
    target: str
    expires: float


@dataclass(frozen=True, eq=False)
class CapabilityClaim:
    authority: object
    term: int
    action: object | None = None


class MeshActivities:
    """Call serially on one event loop. A revision belongs to an owner/key pair.

    Every change fences older projections. Fail closed after a restart: rebuild
    from trusted owner state and start a new transport generation.
    """
    def __init__(self, spec, owners, *, clock=monotonic, journal=None, read_only=()):
        if not owners.keys() <= spec['activities'].keys():
            raise ValueError('Unknown activity')
        self.spec, self.owners, self.clock = spec, dict(owners), clock
        self.endpoints, self.activities, self.revisions = {}, {}, {}
        self.journal = journal
        self.read_only = frozenset(read_only)
        if journal is not None:
            self.revisions = journal.watermarks(self.owners)
        self.offers, self.notices, self._shown = {}, {}, {}
        self._pending_notices = set()
        self._versions = {}
        self._claims = {}
        self._participants = {}
        self.generation = 1

    def _advance(self):
        self._shown.clear()
        self._versions.clear()
        self.generation += 1

    def _expire(self):
        if self.journal is not None:
            self.journal.check()
        now = self.clock()
        for key, activity in list(self.activities.items()):
            if activity.expires <= now:
                self._remove(key)
        for table in (self.offers, self.notices):
            for token, entry in list(table.items()):
                if entry.expires <= now:
                    del table[token]
                    if table is self.notices:
                        self._pending_notices.discard(token)

    def _cancel_pending(self, *, key=None, name=None):
        for token in tuple(self._pending_notices):
            notice = self.notices[token]
            if notice.key == key or notice.target == name:
                self._pending_notices.discard(token)

    def _remove(self, key):
        self._drop_claims(key=key)
        self._cancel_pending(key=key)
        self.activities.pop(key, None)
        self._leave(key=key)
        self.offers.pop(key, None)
        self._advance()

    def bind(self, name, endpoint):
        """A changed grant, audience or connection releases that endpoint's focus."""
        if endpoint.role not in self.spec['profiles'] or not endpoint.control <= endpoint.read:
            raise ValueError('Invalid endpoint')
        project(self.spec, endpoint.role, audience=endpoint.audience, visibility=endpoint.visibility)
        self._leave(name=name)
        self._cancel_pending(name=name)
        self._drop_claims(name=name)
        self.endpoints[name] = replace(endpoint, **{k:frozenset(getattr(endpoint,k))
            for k in ('read','control','inputs','notify','capabilities')})
        for key, item in list(self.activities.items()):
            if item.holder == name:
                self.activities[key] = replace(item, holder=None, claim_token=None)
        for key, offer in list(self.offers.items()):
            if name in (offer.source, offer.target):
                del self.offers[key]
        self._invalidate(name)

    def observe(self, owner, key, revision, *, detail='', ttl=30, private=False, ended=False, replaced=False, level=None,
                duration=None, media=None):
        self._expire()
        if key not in self.owners or self.owners[key] != owner:
            raise PermissionError('Wrong activity owner')
        if type(revision) is not int or revision <= self.revisions.get(key,0):
            raise ValueError('Stale activity revision')
        if (type(ttl) not in (int,float) or not 0 < ttl <= 3600 or type(private) is not bool
                or type(ended) is not bool or type(replaced) is not bool or not isinstance(detail,str)):
            raise ValueError('Invalid activity update')
        if level is not None and (type(level) is not int or not 0 <= level <= 100):
            raise ValueError('Expected a whole percentage')
        if duration is not None and (key != 'timer' or type(duration) is not int or duration <= 0):
            raise ValueError('Expected positive timer seconds')
        if media is not None and not isinstance(media, SeekableMedia):
            raise ValueError('Expected a seekable owner observation')
        if self.journal is not None:
            self.journal.observe(owner,key,revision)
        self.revisions[key] = revision
        previous = self.activities.get(key)
        prior = previous.media if previous else None
        if previous and (prior and prior.identity) != (media and media.identity):
            replaced = True
        if prior and media and (prior.duration != media.duration or prior.timeline_epoch != media.timeline_epoch):
            replaced = True
        if ended:
            if previous:
                self._remove(key)
            return
        private = private or self.spec['activities'][key].get('private',False) is not False
        continuing = previous is not None and private == previous.private and not replaced
        presentation_id = previous.presentation_id if continuing else token_hex(16)
        holder = previous.holder if continuing else None
        token = previous.claim_token if holder is not None else None
        # Record breaks on ingestion, even if no gesture reads the intervening revision.
        progress_since = None
        if media and media.timeline_epoch is not None:
            progress_since = revision
            if (prior and not replaced and previous.owner == owner and previous.private == private
                    and revision == previous.revision + 1 and media.position >= prior.position):
                progress_since = previous.progress_since
        self.activities[key] = Activity(owner,revision,detail[:80],self.clock()+ttl,private,presentation_id,holder,token,level,duration,
                                        media,progress_since)
        if not continuing:
            self._leave(key=key)
            self._drop_claims(key=key)
            self._cancel_pending(key=key)
            self.offers.pop(key,None)
            self._advance()

    def _can(self, name, key, control=False):
        endpoint = self.endpoints.get(name)
        item = self.activities.get(key)
        if not endpoint or endpoint.online is not True or not item or key not in endpoint.read:
            return False
        if item.private and endpoint.audience != 'solo':
            return False
        rows = self.spec['profiles'][endpoint.role]['rows']
        if not any(key in row['items'] for row in rows):
            return False
        return not control or (key not in self.read_only and key in endpoint.control and bool(endpoint.inputs))

    def _leave(self, *, name=None, key=None):
        for (endpoint, activity), link in list(self._participants.items()):
            if endpoint == name or activity == key:
                link.leave()

    def surface(self, name, *, invoked=False, activity=None, adaptation='fixed', start=None, media_for=None,
                chapters_for=None, previews_for=None):
        self._expire()
        endpoint = self.endpoints[name]
        live = {k:dict(detail=v.detail,private=v.private,level=v.level) for k,v in self.activities.items()
                if self._can(name,k)}
        interactive = invoked is True or endpoint.visibility == 'home'
        destinations = {}
        for (endpoint_name, key), link in list(self._participants.items()):
            if endpoint_name == name and key in live:
                link.reconcile()
                if link.joined():
                    destinations[key] = link.authority.destination
        ids = {key:i for i,key in enumerate(self.owners,1) if interactive and self._can(name,key,True)
               and self.activities[key].holder == name}
        self.generation += 1
        if self.journal is not None:
            self.generation = self.journal.version(self.generation)
        claims = {slot:claim for slot,(holder,claim) in sorted(self._claims.items())
                  if interactive and holder == name and slot[0] in live}
        refs = {slot:c.action.definition() for slot,c in claims.items() if c.action is not None}
        adjustments = {}
        timelines = {}
        for slot, claim in list(claims.items()):
            if hasattr(claim.action, 'adjustment'):
                hint = claim.action.adjustment(slot, self.activities[slot[0]])
                if hint is None:
                    del claims[slot], refs[slot]
                    continue
                adjustments[slot] = hint
                if endpoint.audience == 'solo' and hasattr(claim.action, 'presets'):
                    binding = claim.authority.current()
                    if binding and binding.term == claim.term and binding.seat.endpoint == name:
                        presets = claim.action.presets(binding.seat, slot)
                        if presets is not None:
                            hint['presets'] = presets
                if slot[1] == 'seek':
                    timelines[slot] = self.activities[slot[0]].media
                refs[slot]['params_schema'] = {hint['param']:'uint'}
        capabilities = {slot:ref['id'] for slot,ref in refs.items()}
        reserved = set(capabilities.values())
        number = len(self.owners)+1
        for slot in claims.keys():
            if slot not in refs:
                while number in reserved:
                    number += 1
                capabilities[slot] = number
                number += 1
        self._invalidate(name)
        def prepare_seek(slot, hint):
            timeline = timelines.get(slot)
            if timeline is None:
                return
            args = (timeline.identity,timeline.duration)
            hint['chapters'] = chapters_for(*args) if chapters_for else []
            if endpoint.artwork is True and previews_for:
                previews = previews_for(*args)
                if previews:
                    hint['previews'] = previews[:64]
        snapshot = build_surface(self.spec,endpoint.role,version=self.generation,live=live,admitted=set(live),
                             destinations=destinations,
                             activity_ids={k:self.activities[k].presentation_id for k in live} if interactive else None,
                             reduced_motion=endpoint.reduced_motion,start=start,allow_feature=endpoint.allow_feature,
                             artwork=endpoint.artwork,media_for=media_for,
                             capability_ids=capabilities,capability_refs=refs,adjustments=adjustments,prepare_seek=prepare_seek,
                             audience=endpoint.audience,visibility=endpoint.visibility,invoked=invoked,
                             occupied=endpoint.occupied,action_ids=ids,activity=activity,adaptation=adaptation)
        shown = {}
        if snapshot and 'start_page' not in snapshot['definition']['layout']:
            shown = {number:(key,None) for key,number in ids.items()}
            shown.update({number:slot for slot,number in capabilities.items()})
        self._shown[name] = shown
        self._versions[name] = self.generation
        return snapshot

    def dismiss(self, name):
        """Stop accepting view input without terminating the activity."""
        self._leave(name=name)
        self._cancel_pending(name=name)
        self._drop_claims(name=name)
        self._shown.pop(name,None)
        self._versions.pop(name,None)
        for key, item in list(self.activities.items()):
            if item.holder == name:
                self.activities[key] = replace(item, holder=None, claim_token=None)
        for key, offer in list(self.offers.items()):
            if name in (offer.source,offer.target):
                del self.offers[key]

    def _drop_claims(self, *, key=None, name=None):
        for slot,(holder,_) in list(self._claims.items()):
            if slot[0] == key or holder == name:
                del self._claims[slot]

    def _invalidate(self, name):
        self._shown.pop(name,None)
        self._versions.pop(name,None)

    def claim(self, name, key, *, consent, claim_token=None, scope=None):
        self._expire()
        participant = self._participants.get((name, key))
        if participant and claim_token is not participant._token:
            return False
        if consent is not True or not self._can(name,key,True) or self.activities[key].holder is not None:
            return False
        if scope is not None:
            endpoint = self.endpoints[name]
            if (not isinstance(claim_token,CapabilityClaim) or not any(
                    (key,scope,m) in endpoint.capabilities for m in endpoint.inputs)):
                return False
            old = self._claims.get((key,scope))
            if old:
                # The owner already accepted this transfer. Only a newer term
                # from that same arbiter may displace a delayed local claim.
                previous = old[1]
                if previous.authority is not claim_token.authority or claim_token.term <= previous.term:
                    return False
                self._invalidate(old[0])
            self._claims[key,scope] = (name,claim_token)
            self._invalidate(name)
            return True
        if (any(k == key for k,_ in self._claims)
                or any(k == key for k,_,_ in self.endpoints[name].capabilities)):
            return False
        self.activities[key] = replace(self.activities[key],holder=name,claim_token=claim_token)
        self._advance()
        return True

    def held_by(self, key, name, *, claim_token=None, scope=None):
        self._expire()
        if scope is not None:
            claim = self._claims.get((key,scope))
            return (claim is not None and claim[0] == name and self._can(name,key,True)
                    and (claim_token is None or claim[1] is claim_token))
        return (self._can(name,key,True) and self.activities[key].holder == name
                and (claim_token is None or self.activities[key].claim_token is claim_token))

    def release(self, key, name, *, claim_token=None, scope=None):
        if not self.held_by(key,name,claim_token=claim_token,scope=scope):
            return False
        if scope is not None:
            del self._claims[key,scope]
            self._invalidate(name)
            return True
        self.activities[key] = replace(self.activities[key],holder=None,claim_token=None)
        self.offers.pop(key,None)
        self._advance()
        return True

    def prepare(self, source, target, key):
        self._expire()
        if ((target, key) in self._participants or source == target
                or not self._can(source,key,True) or not self._can(target,key,True)
                or self.activities[key].holder != source or self.activities[key].claim_token is not None
                or key in self.offers):
            return None
        offer = Offer(key,source,target,self.clock()+10)
        self.offers[key] = offer
        return offer

    def accept(self, target, offer, *, ready, consent):
        self._expire()
        if not isinstance(offer,Offer) or target != offer.target or self.offers.get(offer.key) is not offer:
            return False
        del self.offers[offer.key]
        if (ready is not True or consent is not True or not self._can(target,offer.key,True)
                or self.activities[offer.key].holder != offer.source):
            return False
        self.activities[offer.key] = replace(self.activities[offer.key],holder=target)
        self._advance()
        return True

    def resolve(self, name, generation, action_id, modality, *, scope=None):
        """Resolve an already authenticated input. No remote command is executed."""
        self._expire()
        if (type(generation) is not int or generation != self._versions.get(name) or type(action_id) is not int
                or name not in self.endpoints
                or modality not in self.endpoints[name].inputs or action_id not in self._shown.get(name,())):
            return None
        key, expected = self._shown[name][action_id]
        if scope != expected or (scope is not None and (key,scope,modality) not in self.endpoints[name].capabilities):
            return None
        if self.held_by(key,name,scope=scope):
            return self.owners[key],key
        return None

    def _eligible(self, name, key):
        if not self._can(name,key):
            return False
        endpoint = self.endpoints[name]
        return (endpoint.occupied is False and key in endpoint.notify and endpoint.visibility != 'quiet'
                and (endpoint.visibility != 'ambient' or key in self.spec['policy'].get('ambient',[])))

    def take_notice(self, occurrence, name):
        """One-shot final check immediately before host delivery. Never retries."""
        self._expire()
        if occurrence not in self._pending_notices:
            return None
        notice = self.notices[occurrence]
        if notice.target != name:
            return None
        self._pending_notices.remove(occurrence)
        return notice.key if self._eligible(name,notice.key) else None

    def route(self, occurrence, key, candidates, *, deadline):
        """Reserve at most one non-interrupting visual destination per occurrence."""
        self._expire()
        if (not isinstance(occurrence,str) or not occurrence or len(occurrence)>128
                or type(deadline) not in (int,float) or not isfinite(deadline)
                or not self.clock() < deadline <= self.clock()+3600 or occurrence in self.notices
                or len(self.notices)>=1024):
            return None
        for name in candidates:
            if not self._eligible(name,key):
                continue
            remaining = deadline - self.clock()
            if remaining <= 0 or (self.journal is not None and not self.journal.reserve(occurrence,remaining)):
                return None
            self.notices[occurrence] = Offer(key,self.owners[key],name,deadline)
            self._pending_notices.add(occurrence)
            return name
        return None
