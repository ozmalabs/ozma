"""Bob's local, transport-free Matrix review and admission fixture."""

import hashlib
import time
import uuid
from pathlib import Path

from controller.sharing import SharingManager


TILES = ("window", "camera")
MAX_SECONDS = 30 * 60


def _valid_expiry(value, now):
    return type(value) in (int, float) and now < value < float("inf")


class Receiver:
    def __init__(self, root: Path, now=time.time, monotonic=time.monotonic):
        self._now = now
        self._monotonic = monotonic
        self._seen = root / "reviewed"
        self._seen.mkdir(parents=True, exist_ok=True)
        self.sharing = SharingManager(root / "sharing.json", controller_id="bob-controller")
        if self.sharing.get_peer("alice-controller") is None:
            self.sharing.add_peer("alice-controller", "alice", "Alice", "alice.invalid")
        self.disconnect()

    def _has_alice(self):
        peer = self.sharing.get_peer("alice-controller")
        return peer is not None and peer.owner_user_id == "alice"

    def review(self, offer: dict) -> dict:
        """Explicit local approval consumes the offer even if Bob restarts pending."""
        now, tick = self._now(), self._monotonic()
        offer_id = offer.get("id")
        expiry = offer.get("expires_at")
        if (not self._has_alice() or not isinstance(offer_id, str) or not offer_id.strip()
                or offer.get("tiles") != list(TILES) or not _valid_expiry(expiry, now)):
            raise ValueError("invalid or expired offer")

        # Exclusive creation also handles simultaneous reviews and arbitrary ID text.
        marker = self._seen / hashlib.sha256(offer_id.encode()).hexdigest()
        try:
            marker.touch(mode=0o600, exist_ok=False)
        except FileExistsError:
            raise ValueError("offer already reviewed") from None

        self.disconnect()
        self._offer_id = offer_id
        self._request_id = uuid.uuid4().hex
        self._expiry = min(expiry, now + MAX_SECONDS)
        self._deadline = tick + (self._expiry - now)
        return {"offer_id": offer_id, "request_id": self._request_id,
                "audience": self.sharing.controller_id, "tiles": list(TILES)}

    def _live(self, now, tick):
        if self._offer_id is None:
            return False
        if now < self._expiry and tick < self._deadline and self._has_alice():
            return True
        self.disconnect()
        return False

    def apply(self, reply: dict) -> None:
        now, tick = self._now(), self._monotonic()
        if (not self._live(now, tick) or reply.get("offer_id") != self._offer_id
                or reply.get("request_id") != self._request_id):
            return

        state = reply.get("state")
        expiry = reply.get("expires_at")
        if not _valid_expiry(expiry, now):
            self.disconnect()
            return
        # Replies can shorten either deadline, never renew the local approval.
        self._expiry = min(self._expiry, expiry)
        self._deadline = min(self._deadline, tick + (self._expiry - now))
        if state == "pending" and not self._active and not reply.get("tiles"):
            return
        if state == "active" and reply.get("tiles") == list(TILES):
            self._active = True
        else:
            self.disconnect()

    def views(self) -> list[str]:
        if self._live(self._now(), self._monotonic()) and self._active:
            return list(TILES)
        return []

    def disconnect(self) -> None:
        self._offer_id = self._request_id = None
        self._active = False
