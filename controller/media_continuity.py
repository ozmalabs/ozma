"""Move a media presentation and one existing scoped control on a serial host.

The host binds both ActivityLinks to authenticated connections. Stage only on
the target connection; a staged view is inert until the host publishes the new
surface. Discard staged views on disconnect/timeout. No provider activation.
"""
import asyncio
from datetime import datetime, timezone
from secrets import token_hex

from .media_choices import MediaChoices, MediaChoiceSelection
from .mesh_activity_owner import ActivityLink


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
                   generation, revision, action_id, modality, consent, stage, timeout=5):
        """Return the committed binding or None. stage(target seat, view) awaits
        explicit receiver consent and readiness for this one-use view ID.
        The source gesture and payload must come from the current presentation.
        """
        owner, mesh = source.authority, source.mesh
        if consent is not True or not isinstance(payload, dict):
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
            try:
                reply = await asyncio.wait_for(stage(target.seat, view), min(timeout, 10))
            except (OSError, EOFError, ValueError, asyncio.TimeoutError):
                return None
            if (not isinstance(reply, dict) or reply.keys() != {'view_id', 'ready', 'consent'}
                    or reply['view_id'] != view_id or reply['ready'] is not True
                    or reply['consent'] is not True or owner.pending != transfer
                    or mesh.activities.get(owner.key) is not item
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
            return binding
        finally:
            if owner.pending == transfer:
                owner.accept(target.seat, transfer, ready=False, consent=False)
