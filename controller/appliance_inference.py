"""A6 lab only: one synchronous inference slot, no capture or network adapter."""

import math
import time
from dataclasses import dataclass
from struct import Struct
from threading import Lock
from typing import Literal


PCM = Struct('<320h')
MODEL = ('goertzel-1000hz', '1')


@dataclass(frozen=True)
class Request:
    operation: str = 'detect-tone'
    input_format: str = 's16le/16000/mono/20ms'
    model: tuple[str, str] | None = MODEL


@dataclass(frozen=True)
class Offer:
    provider: str
    kind: Literal['fixed-event', 'model', 'general-compute']
    request: Request
    locality: Literal['local', 'remote']
    expires: float  # monotonic seconds
    slots: int = 1
    available: bool = True


@dataclass(frozen=True)
class Policy:
    input_granted: bool = False
    local_only: bool = True
    remote_granted: bool = False
    notify: bool = False
    act: bool = False

    def permits_effect(self, effect: str) -> bool:
        return {'notify': self.notify, 'act': self.act}.get(effect, False)


@dataclass(frozen=True, eq=False)
class Lease:
    expires: float


def detect(frame: bytes) -> bool:
    """Goertzel bin 20; require both absolute amplitude and spectral purity."""
    coefficient = 2 * math.cos(2 * math.pi * 1000 / 16000)
    prev = older = energy = 0.0
    for sample in PCM.unpack(frame):
        energy += sample * sample
        prev, older = sample + coefficient * prev - older, prev
    power = prev**2 + older**2 - coefficient * prev * older
    return power > (320 * 500 / 2)**2 and 2 * power > 0.65 * 320 * energy


class Slot:
    """Local fixture for W1 admission. Recheck live policy at every frame."""

    def __init__(self, offer: Offer, clock=time.monotonic):
        self.offer = offer
        self.clock = clock
        self._active = None
        self._lock = Lock()

    def _check(self, request: Request, policy: Policy):
        offer = self.offer
        if not policy.input_granted:
            raise PermissionError('input denied')
        if offer.locality == 'remote' and (policy.local_only or not policy.remote_granted):
            raise PermissionError('remote denied')
        if not offer.available or not self.clock() < offer.expires:
            raise RuntimeError('unavailable')
        if request != offer.request:
            raise ValueError('incompatible request')
        if (offer.provider, offer.kind, offer.locality, offer.request, offer.slots) != (
            'cpu', 'model', 'local', Request(), 1
        ):
            raise RuntimeError('no compatible adapter')

    def acquire(self, request: Request, policy: Policy, ttl: float) -> Lease:
        with self._lock:
            self._check(request, policy)
            now = self.clock()
            if not math.isfinite(ttl) or ttl <= 0:
                raise ValueError('invalid lifetime')
            if self._active and now < self._active.expires:
                raise RuntimeError('overloaded')
            self._active = Lease(min(now + ttl, self.offer.expires))
            return self._active

    def observe(self, lease: Lease, frame: bytes, policy: Policy) -> bool:
        with self._lock:
            if self._active is None or self._active is not lease:
                raise RuntimeError('invalid lease')
            try:
                if not self.clock() < lease.expires:
                    raise RuntimeError('expired lease')
                self._check(Request(), policy)
                if len(frame) != PCM.size:
                    raise ValueError('invalid frame')
                return detect(frame)
            except Exception:
                self._active = None
                raise

    def stop(self, lease: Lease):
        with self._lock:
            if self._active is lease:
                self._active = None

    def restart(self):
        with self._lock:
            self._active = None
