"""Alice's local two-display fixture. The caller serializes all operations."""

import time
from pathlib import Path
from uuid import uuid4

from controller.sharing import SharingManager


TILES = ("window", "camera")
AUDIENCE = "bob-controller"
ISSUER = "alice-controller"


class Publisher:
    def __init__(self, root: Path, now=time.time, monotonic=time.monotonic):
        self._now = now
        self._monotonic = monotonic
        self._sources = {tile: uuid4().hex for tile in TILES}
        self._sharing = SharingManager(
            root / "shares.json", controller_id=ISSUER, ownership_resolver=self._owner
        )
        self._offer_id = None
        self._expires_at = 0
        # Consent lives only in memory. This store belongs exclusively to Alice.
        self.withdraw()

    def _owner(self, kind, source):
        if kind == "display" and source in self._sources.values():
            return "alice"
        return None

    def withdraw(self):
        self._closed = True
        self._approved = False
        self._request_id = None
        self._grants = {}
        for grant in self._sharing.list_all_grants():
            if not grant.revoked:
                self._sharing.revoke_grant(grant.id)

    def replace_camera(self):
        self.withdraw()
        self._sources["camera"] = uuid4().hex

    def _current(self):
        if not self._closed and (
            self._now() >= self._expires_at or self._monotonic() >= self._deadline
            or self._snapshot != self._sources
        ):
            self.withdraw()
        return not self._closed

    def offer(self) -> dict:
        if not self._current():
            self._offer_id = uuid4().hex
            self._snapshot = self._sources.copy()
            self._deadline = self._monotonic() + 1800
            self._expires_at = self._now() + 1800
            self._closed = False
        return {"id": self._offer_id, "expires_at": self._expires_at, "tiles": list(TILES)}

    def approve(self):
        self._approved = self._current()

    def _verify_group(self):
        if not self._grants:
            # SharingManager uses wall time even when the demo clock is injected.
            deadline = self._expires_at
            if self._now is not time.time:
                deadline = time.time() + (deadline - self._now())
            for tile, source in self._snapshot.items():
                grant = self._sharing.create_grant(
                    "alice", "bob", "display", source, ["read"], alias=tile,
                    expires_at=deadline,
                )
                self._grants[tile] = grant.id

        for tile, source in self._snapshot.items():
            token = self._sharing.issue_grant_token(self._grants[tile], AUDIENCE)
            claims = self._sharing.verify_grant_token(
                token, AUDIENCE, expected_resource_id=source, expected_issuer=ISSUER
            )
            if (not claims or claims["grantor"] != self._owner("display", source)
                    or claims["grantee"] != "bob" or claims["resource_type"] != "display"
                    or claims["scope"] != ["read"]):
                return False
        return self._current()

    def request(self, body: dict) -> dict:
        if (not isinstance(body, dict)
                or body.keys() != {"offer_id", "request_id", "audience", "tiles"}
                or any(not isinstance(body[k], str) or not body[k].strip()
                       for k in ("offer_id", "request_id"))):
            raise ValueError("invalid tile request")
        offer_id, request_id = body["offer_id"], body["request_id"]

        def reply(state):
            return {"state": state, "offer_id": offer_id, "request_id": request_id,
                    "tiles": list(TILES) if state == "active" else [],
                    "expires_at": self._expires_at if offer_id == self._offer_id else 0}

        if not self._current() or offer_id != self._offer_id:
            return reply("closed")
        if (body["audience"] != AUDIENCE or body["tiles"] != list(TILES)
                or self._request_id not in (None, request_id)):
            return reply("denied")
        self._request_id = request_id
        if not self._approved:
            return reply("pending")
        try:
            if self._verify_group():
                return reply("active")
        except (PermissionError, ValueError):
            pass  # Ownership lost, grant revoked, or token lifetime exhausted.
        except Exception:
            self.withdraw()
            raise
        self.withdraw()
        return reply("closed")
