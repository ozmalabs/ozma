"""Move a media presentation and one existing scoped control on a serial host.

The host binds both ActivityLinks to authenticated connections. Stage only on
the target connection; a staged view is inert until the host publishes the new
surface. Discard staged views on disconnect/timeout. No provider activation.
"""
import asyncio
from dataclasses import dataclass
from datetime import datetime, timezone
from secrets import token_hex

from .media_choices import MediaChoices, MediaChoiceSelection
from .mesh_activity_owner import ActivityLink, Binding


@dataclass(frozen=True)
class Activation:
    binding: Binding
    view_id: str
    revision: int
    position: int
    epoch: int

    def message(self):
        return dict(activate=self.view_id, revision=self.revision,
                    position=self.position, epoch=self.epoch)


class MediaContinuity:
    def __init__(self, choices: MediaChoices, subject, request, *, scope_for, playing,
                 now=lambda: datetime.now(timezone.utc)):
        """playing() supplies the owner's current host-only MediaChoiceSelection.

        scope_for(seat) resolves the authenticated viewer. This path requires
        the exact representation as timeline identity and a positive epoch.
        """
        self.choices, self.subject, self.request = choices, subject, request
        self.scope_for, self.playing, self.now = scope_for, playing, now

    def _eligible(self, source, target, payload, selection):
        owner, mesh = source.authority, source.mesh
        key, scope = owner.key, owner.scope
        endpoint = mesh.endpoints.get(target.seat.endpoint)
        if (scope is None or target.authority is not owner or target.mesh is not mesh
                or source.seat.endpoint == target.seat.endpoint or not target.connected
                or target.binding is not None or not endpoint or endpoint.occupied is not False
                or endpoint.visibility != 'home' or not source.reconcile()
                or not mesh._can(target.seat.endpoint, key, True)
                or not any((key, scope, mode) in endpoint.capabilities for mode in endpoint.inputs)
                or any(self.scope_for(link.seat) != self.request.principal_scope
                       for link in (source, target))):
            return False
        media = mesh.activities[key].media
        return (media is not None and media.timeline_epoch is not None
                and isinstance(selection, MediaChoiceSelection)
                and media.identity == selection.representation and self.playing() == selection
                and self.choices.submit(self.request.principal_scope, self.subject, self.request,
                                        payload, at=self.now()) == selection)

    async def move(self, source: ActivityLink, target: ActivityLink, payload, *,
                   generation, revision, action_id, modality, consent, stage, timeout=5,
                   allow_progress=False):
        """Return the committed binding or None. With allow_progress=True return
        an Activation instead; publish its message with the new surface generation.
        stage(target seat, view) awaits
        explicit receiver consent and readiness for this one-use view ID.
        The source gesture and payload must come from the current presentation.
        """
        owner, mesh = source.authority, source.mesh
        if (consent is not True or not isinstance(payload, dict) or type(allow_progress) is not bool
                or (allow_progress and owner.scope != 'seek')):
            return None
        payload = dict(payload)
        selection = self.playing()
        if (not self._eligible(source, target, payload, selection)
                or not source._resolved(generation, action_id, modality)):
            return None
        item = mesh.activities[owner.key]
        # Ordinary progress need not invalidate a mesh surface generation.
        if type(revision) is not int or item.revision != revision:
            return None
        endpoint = mesh.endpoints[target.seat.endpoint]
        transfer = owner.prepare(source.seat, source.binding, target.seat)
        if not transfer:
            return None
        try:
            view_id = token_hex(16)
            view = dict(view_id=view_id, revision=item.revision, choice=payload.copy(),
                        epoch=item.media.timeline_epoch, position=item.media.position,
                        duration=item.media.duration)
            expected = dict(view_id=view_id, ready=True, consent=True)
            if allow_progress:
                view['follow_progress'] = expected['follow_progress'] = True
            try:
                reply = await asyncio.wait_for(stage(target.seat, view), min(timeout, 10))
            except (OSError, EOFError, ValueError, asyncio.TimeoutError):
                return None
            current = mesh.activities.get(owner.key)
            # progress_since records every intervening break, including a rewind
            # followed by a return to the original position before the reply.
            if current is not item and not (allow_progress and current is not None
                    and current.progress_since is not None
                    and current.progress_since <= revision < current.revision):
                return None
            if (not isinstance(reply, dict) or reply.keys() != expected.keys()
                    or reply['view_id'] != view_id or any(reply[k] is not True for k in expected if k != 'view_id')
                    or owner.pending != transfer
                    or mesh.endpoints.get(target.seat.endpoint) is not endpoint
                    or not self._eligible(source, target, payload, selection)
                    or not source._resolved(generation, action_id, modality)):
                return None
            # No suspension between the final checks and publishing the new term.
            binding = owner.accept(target.seat, transfer, ready=True, consent=True)
            if not binding:
                return None
            if not target.attach(binding, consent=True):
                raise RuntimeError('Lost media claim during local commit')
            source.reconcile()
            if allow_progress:
                return Activation(binding, view_id, current.revision, current.media.position,
                                  current.media.timeline_epoch)
            return binding
        finally:
            if owner.pending == transfer:
                owner.accept(target.seat, transfer, ready=False, consent=False)
