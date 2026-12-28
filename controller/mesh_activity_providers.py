"""Read-only adapters. Host supplies ordered, authenticated snapshots."""
from .picture_moonfin import MoonfinObserver


class MoonfinActivity:
    def __init__(self, mesh, device_id, *, owner, key, ttl=30):
        if key not in mesh.read_only or mesh.owners.get(key) != owner:
            raise ValueError('Moonfin requires a dedicated read-only binding')
        self.mesh, self.owner, self.key, self.ttl = mesh, owner, key, ttl
        self.device_id = device_id
        self.observer = MoonfinObserver(device_id)
        self.identity = None
        self.paused = None

    def update(self, sessions):
        event = self.observer.update(sessions)
        rows = [s for s in sessions if s.get('DeviceId') == self.device_id]
        row = rows[0] if len(rows)==1 else {}
        item = row.get('NowPlayingItem')
        item_id = item.get('Id') if isinstance(item,dict) else None
        active = isinstance(item_id,str) and bool(item_id.strip())
        state = row.get('PlayState')
        identity = (row.get('Id'),item_id,state.get('PlaySessionId') if isinstance(state,dict) else None) if active else None
        if event:
            self.paused = event.get('paused')
        if not active and self.key not in self.mesh.activities:
            self.identity = None
            return event
        detail = 'Paused' if self.paused is True else 'Playing' if self.paused is False else 'Media active'
        # Unchanged successful reads renew freshness. Failures never synthesize a stop.
        self.mesh.observe(self.owner,self.key,self.mesh.revisions.get(self.key,0)+1,
                          detail=detail,ttl=self.ttl,private=True,ended=not active,
                          replaced=identity != self.identity)
        self.identity = identity
        return event

    async def sample(self, router):
        return self.update(await router.moonfin_sessions(self.device_id))


def observe_job(mesh, owner, key, revision, *, phase, percent=None, ttl=30, private=True, replaced=False):
    """Map an owner's job state to a bounded reading without exposing command lines."""
    labels = {'queued':'Queued','running':'Running','complete':'Complete','failed':'Failed','removed':''}
    if phase not in labels or (percent is not None and (type(percent) is not int or not 0 <= percent <= 100)):
        raise ValueError('Invalid job observation')
    detail = labels[phase] + (f' · {percent}%' if percent is not None and phase=='running' else '')
    mesh.observe(owner,key,revision,detail=detail,private=private,ttl=ttl,ended=phase=='removed',replaced=replaced,
                 level=percent if phase=='running' else None)


def observe_timer(mesh, owner, key, revision, *, remaining, duration, private=True, ttl=30):
    """Seconds from one owner snapshot. Round up so an active timer never shows zero."""
    if type(remaining) is not int or type(duration) is not int or not 0 <= remaining <= duration or duration <= 0:
        raise ValueError('Expected a valid timer interval')
    detail = f'{remaining//60}:{remaining%60:02d} remaining' if remaining else 'Ready'
    mesh.observe(owner,key,revision,detail=detail,private=private,ttl=ttl,
                 level=(remaining*100+duration-1)//duration,duration=duration)


def observe_brightness(mesh, owner, key, revision, *, percent, private=True, ttl=30):
    """Use confirmed brightness only; never promote a requested setpoint."""
    if type(percent) is not int or not 0 <= percent <= 100:
        raise ValueError('Expected a confirmed whole percentage')
    mesh.observe(owner,key,revision,detail=f'Brightness · {percent}%',level=percent,private=private,ttl=ttl)
