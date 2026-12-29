"""Host-local participation controls; publish only with a current authenticated seat."""
from secrets import token_hex

from .mesh_activity_owner import ParticipatingOwner


class ParticipationReview:
    """Bind one visible activity to explicit one-shot controls for its current view."""
    def __init__(self, link, snapshot, *, current, destinations=(), ready=None):
        self.link, self.current, self.ready = link, current, ready
        self.actions = {}
        owner = link.authority
        doc = snapshot['definition']
        self.generation = doc['version']
        ir = doc.get('meta', {}).get('ozma_ir', {})
        self.key = owner.key + '.label'
        hint = ir.get('composition', ir).get('activities', {}).get(self.key, {})
        self.identity = hint.get('id')
        self.binding = link.binding
        self.destination = owner.destination if isinstance(owner, ParticipatingOwner) else None
        if not isinstance(owner, ParticipatingOwner) or not self.valid():
            raise PermissionError('Activity not available')
        self.joined = link.joined()
        if self.joined:
            self.actions[token_hex(16)] = ('Leave activity', None)
            if self.binding and self.destination and callable(ready) and link.reconcile():
                for label in tuple(destinations)[:6]:
                    if (owner._label(label) and label != self.destination
                            and owner.can_move(link.seat, owner.key, label) is True):
                        self.actions[token_hex(16)] = (f'Move execution to {label}', label)
        elif owner.participate(link.seat, owner.key) is True:
            self.actions[token_hex(16)] = ('Join as participant', None)

    def valid(self):
        link = self.link
        mesh, name = link.mesh, link.seat.endpoint
        mesh._expire()
        endpoint = mesh.endpoints.get(name)
        activity = mesh.activities.get(link.authority.key)
        return (self.current() is True and link.connected and endpoint and endpoint.online
                and endpoint.visibility == 'home' and endpoint.occupied is False
                and activity and activity.presentation_id == self.identity
                and mesh._versions.get(name) == self.generation and mesh._can(name,link.authority.key)
                and link.binding == self.binding and link.authority.destination == self.destination)

    def controls(self):
        if not self.valid() or self.joined != self.link.joined():
            return []
        return [dict(label=label, choice=token, field=self.key, identity=self.identity)
                for token, (label, _) in self.actions.items()]

    def submit(self, choice):
        if not isinstance(choice, str) or choice not in self.actions or not self.controls():
            return 'denied'
        _, destination = self.actions[choice]
        self.actions.clear()
        if destination:
            if self.ready(destination) is not True or not self.valid():
                return 'denied'
            return self.link.move_execution(self.generation, self.link.authority.sequence + 1,
                                            destination, ready=True, consent=True)
        changed = self.link.leave() if self.joined else self.link.join(consent=True)
        return 'confirmed' if changed else 'denied'
