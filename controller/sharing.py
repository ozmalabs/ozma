# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
Cross-user resource sharing.

Handles sharing machines, services, audio outputs, and displays between
users on linked controllers.  Works on the local LAN (controller-to-
controller WireGuard mesh) and across the internet via Ozma Connect relay.

The same mechanism serves both housemates (LAN) and remote friends (relay).
Only the transport differs.

Persistence: ``shares.json`` next to main.py.
"""

from __future__ import annotations

import asyncio
import base64
import binascii
import hashlib
import hmac
import json
import logging
import os
import secrets
import tempfile
import time
import uuid
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable
from urllib.parse import quote

try:
    from .api_origin import parse_https_origin
except ImportError:
    from api_origin import parse_https_origin

log = logging.getLogger("ozma.sharing")

# ── Grant token format ───────────────────────────────────────────────────
#
# Peer controllers authenticate cross-controller proxy requests with a
# short-lived, HMAC-SHA-256 signed capability token.  The token is bound to a
# specific grant and audience so a header (or a leaked token) cannot be
# replayed against another peer or resource.
#
# Wire format: ``ozg1.<base64url(payload)>.<base64url(mac)>``

TOKEN_PREFIX = "ozg1"
TOKEN_VERSION = 1
TOKEN_PROFILE = "ozma-share-grant-v1"
TOKEN_DEFAULT_TTL = 300          # 5 minutes
TOKEN_MAX_TTL = 3600             # hard ceiling, even for long-lived grants
TOKEN_CLOCK_SKEW = 60            # tolerate small clock drift
SHARING_KEY_BYTES = 32
SHARES_FILE_MODE = 0o600
SHARES_DIR_MODE = 0o700


class GrantOwnershipError(PermissionError):
    """The grantor does not own/control the resource, or it cannot be verified."""


def _b64url_encode(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def _b64url_decode(text: str) -> bytes:
    padded = text + "=" * (-len(text) % 4)
    try:
        return base64.urlsafe_b64decode(padded.encode("ascii"))
    except (binascii.Error, ValueError, UnicodeEncodeError) as exc:
        raise ValueError("invalid base64url") from exc


def _write_private_file(path: Path, data: bytes, mode: int = SHARES_FILE_MODE) -> None:
    """Atomically write ``data`` to ``path`` with restrictive permissions."""
    path.parent.mkdir(parents=True, exist_ok=True, mode=SHARES_DIR_MODE)
    try:
        if path.parent.stat().st_mode & 0o077:
            os.chmod(path.parent, SHARES_DIR_MODE)
    except OSError:
        pass
    fd, tmp_name = tempfile.mkstemp(
        prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent)
    )
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp_name, mode)
        os.replace(tmp_name, path)
        os.chmod(path, mode)
    except BaseException:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


# ── Data models ──────────────────────────────────────────────────────────

@dataclass
class ShareGrant:
    """A grant giving one user access to another user's resource."""
    id: str
    grantor_user_id: str             # user sharing the resource
    grantee_user_id: str             # user receiving access
    resource_type: str               # "service" | "node" | "audio_output" | "display"
    resource_id: str                 # ServiceDefinition.id, node_id, etc.
    permissions: list[str] = field(default_factory=lambda: ["read"])
    alias: str = ""                  # "bobsjellyfin" (grantee's namespace)
    expires_at: float = 0.0          # 0 = no expiry
    created_at: float = 0.0
    revoked: bool = False

    @property
    def expired(self) -> bool:
        return self.expires_at > 0 and time.time() > self.expires_at

    @property
    def active(self) -> bool:
        return not self.revoked and not self.expired

    def to_dict(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "grantor_user_id": self.grantor_user_id,
            "grantee_user_id": self.grantee_user_id,
            "resource_type": self.resource_type,
            "resource_id": self.resource_id,
            "permissions": self.permissions,
            "alias": self.alias,
            "expires_at": self.expires_at,
            "created_at": self.created_at,
            "revoked": self.revoked,
            "active": self.active,
        }

    @classmethod
    def from_dict(cls, d: dict[str, Any]) -> ShareGrant:
        return cls(
            id=d["id"],
            grantor_user_id=d["grantor_user_id"],
            grantee_user_id=d["grantee_user_id"],
            resource_type=d.get("resource_type", "service"),
            resource_id=d.get("resource_id", ""),
            permissions=d.get("permissions", ["read"]),
            alias=d.get("alias", ""),
            expires_at=d.get("expires_at", 0.0),
            created_at=d.get("created_at", 0.0),
            revoked=d.get("revoked", False),
        )


@dataclass
class PeerController:
    """A linked controller belonging to another user."""
    id: str                          # controller identity (ed25519 pubkey fingerprint)
    owner_user_id: str
    name: str
    host: str                        # IP address (LAN or mesh overlay)
    port: int = 7380
    last_seen: float = 0.0
    online: bool = False
    transport: str = "lan"           # "lan" | "relay"
    auto_discovered: bool = False    # True = linked automatically via mDNS
    api_origin: str = ""              # Validated advertised HTTPS origin, when available

    def to_dict(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "owner_user_id": self.owner_user_id,
            "name": self.name,
            "host": self.host,
            "port": self.port,
            "last_seen": self.last_seen,
            "online": self.online,
            "transport": self.transport,
            "auto_discovered": self.auto_discovered,
            "api_origin": self.api_origin,
        }

    @classmethod
    def from_dict(cls, d: dict[str, Any]) -> PeerController:
        return cls(
            id=d["id"],
            owner_user_id=d.get("owner_user_id", ""),
            name=d.get("name", ""),
            host=d.get("host", ""),
            port=d.get("port", 7380),
            last_seen=d.get("last_seen", 0.0),
            online=d.get("online", False),
            transport=d.get("transport", "lan"),
            auto_discovered=d.get("auto_discovered", False),
            api_origin=d.get("api_origin", ""),
        )


def _peer_api_base_url(peer: PeerController) -> str:
    """Resolve a stored peer to its validated TLS origin or legacy endpoint."""
    if peer.api_origin:
        return parse_https_origin(peer.api_origin)
    return f"http://{peer.host}:{peer.port}"


# ── Sharing manager ─────────────────────────────────────────────────────

class SharingManager:
    """Manages share grants and peer controller connections."""

    def __init__(self, path: Path, *,
                 controller_id: str = "",
                 signing_key: bytes | None = None,
                 ownership_resolver: Callable[[str, str], str | None] | None = None,
                 token_ttl: int = TOKEN_DEFAULT_TTL) -> None:
        self._path = path
        self._grants: dict[str, ShareGrant] = {}
        self._peers: dict[str, PeerController] = {}
        self._health_task: asyncio.Task | None = None
        self.controller_id = controller_id
        self._ownership_resolver = ownership_resolver
        self._token_ttl = max(1, min(int(token_ttl), TOKEN_MAX_TTL))
        self._key_path = path.with_suffix(".key")
        self._token_key = self._load_or_create_key(signing_key)
        self._load()

    # ── Persistence ──────────────────────────────────────────────────

    def _load_or_create_key(self, signing_key: bytes | None) -> bytes:
        if signing_key is not None:
            if not isinstance(signing_key, bytes) or len(signing_key) < SHARING_KEY_BYTES:
                raise ValueError("sharing signing key must be at least 32 bytes")
            return signing_key
        if self._key_path.exists():
            try:
                key = self._key_path.read_bytes()
                os.chmod(self._key_path, SHARES_FILE_MODE)
            except OSError as exc:
                raise RuntimeError(f"cannot read sharing key: {exc}") from exc
            if len(key) < SHARING_KEY_BYTES:
                raise RuntimeError("sharing key is too short")
            return key
        key = secrets.token_bytes(SHARING_KEY_BYTES)
        _write_private_file(self._key_path, key)
        log.info("Generated sharing token key %s", self._key_path.name)
        return key

    def _load(self) -> None:
        if not self._path.exists():
            return
        try:
            os.chmod(self._path, SHARES_FILE_MODE)
        except OSError:
            pass
        try:
            data = json.loads(self._path.read_text())
            for gd in data.get("grants", []):
                g = ShareGrant.from_dict(gd)
                self._grants[g.id] = g
            for pd in data.get("peers", []):
                p = PeerController.from_dict(pd)
                self._peers[p.id] = p
            log.info("Loaded %d grant(s), %d peer(s) from %s",
                     len(self._grants), len(self._peers), self._path.name)
        except Exception as e:
            log.warning("Failed to load shares: %s", e)

    def _save(self) -> None:
        data: dict[str, Any] = {
            "grants": [g.to_dict() for g in self._grants.values()],
            "peers": [p.to_dict() for p in self._peers.values()],
        }
        payload = json.dumps(data, indent=2).encode("utf-8")
        _write_private_file(self._path, payload)

    # ── Lifecycle ────────────────────────────────────────────────────

    async def start(self) -> None:
        self._health_task = asyncio.create_task(
            self._peer_health_monitor(), name="peer-health"
        )

    async def stop(self) -> None:
        if self._health_task:
            self._health_task.cancel()

    # ── Grant CRUD ───────────────────────────────────────────────────

    def create_grant(self, grantor_user_id: str, grantee_user_id: str,
                     resource_type: str, resource_id: str,
                     permissions: list[str] | None = None,
                     alias: str = "",
                     expires_at: float = 0.0,
                     *,
                     is_admin: bool = False) -> ShareGrant:
        # Security: the grantor must own/control the resource unless an admin
        # is deliberately overriding. Unknown resources fail closed.
        self._require_resource_ownership(
            grantor_user_id, resource_type, resource_id, is_admin=is_admin
        )
        grant = ShareGrant(
            id=str(uuid.uuid4()),
            grantor_user_id=grantor_user_id,
            grantee_user_id=grantee_user_id,
            resource_type=resource_type,
            resource_id=resource_id,
            permissions=permissions or ["read"],
            alias=alias,
            expires_at=expires_at,
            created_at=time.time(),
        )
        self._grants[grant.id] = grant
        self._save()
        log.info("Created share grant %s: %s → %s (%s/%s)",
                 grant.id, grantor_user_id, grantee_user_id,
                 resource_type, resource_id)
        return grant

    def _require_resource_ownership(self, grantor_user_id: str,
                                    resource_type: str, resource_id: str,
                                    *, is_admin: bool = False) -> None:
        if is_admin:
            return
        if not self._ownership_resolver:
            raise GrantOwnershipError(
                "resource ownership cannot be verified by this controller"
            )
        try:
            owner_user_id = self._ownership_resolver(resource_type, resource_id)
        except Exception as exc:
            raise GrantOwnershipError(
                f"failed to resolve owner for {resource_type}/{resource_id}"
            ) from exc
        if owner_user_id is None:
            raise GrantOwnershipError(
                f"{resource_type} '{resource_id}' does not exist or cannot be shared"
            )
        if owner_user_id and not hmac.compare_digest(
            str(owner_user_id), str(grantor_user_id)
        ):
            raise GrantOwnershipError(
                f"grantor does not own {resource_type} '{resource_id}'"
            )

    # ── Grant tokens ─────────────────────────────────────────────────

    def issue_grant_token(self, grant: ShareGrant | str, audience: str,
                          *, ttl: int | None = None) -> str:
        """Mint a short-lived HMAC-SHA-256 capability token for a grant.

        The token is bound to the grant's immutable identifiers, the peer
        controller identified by ``audience``, and the grant's permission
        scope. It is refused for revoked/expired grants.
        """
        if isinstance(grant, str):
            resolved = self._grants.get(grant)
            if resolved is None:
                raise ValueError("grant not found")
            grant = resolved
        if not grant.active:
            raise ValueError("grant is not active")
        if not audience:
            raise ValueError("token audience is required")
        now = int(time.time())
        lifetime = self._token_ttl if ttl is None else max(1, min(int(ttl), TOKEN_MAX_TTL))
        expires_at = now + lifetime
        if grant.expires_at > 0:
            expires_at = min(expires_at, int(grant.expires_at))
        if expires_at <= now:
            raise ValueError("grant expires before the token could be used")
        claims: dict[str, Any] = {
            "ver": TOKEN_VERSION,
            "profile": TOKEN_PROFILE,
            "jti": secrets.token_urlsafe(16),
            "iss": self.controller_id,
            "aud": audience,
            "grant_id": grant.id,
            "grantor": grant.grantor_user_id,
            "grantee": grant.grantee_user_id,
            "resource_type": grant.resource_type,
            "resource_id": grant.resource_id,
            "scope": list(grant.permissions),
            "iat": now,
            "exp": expires_at,
        }
        payload = _b64url_encode(json.dumps(
            claims, separators=(",", ":"), sort_keys=True
        ).encode("utf-8"))
        signing_input = f"{TOKEN_PREFIX}.{payload}".encode("ascii")
        mac = hmac.new(self._token_key, signing_input, hashlib.sha256).digest()
        return f"{TOKEN_PREFIX}.{payload}.{_b64url_encode(mac)}"

    def verify_grant_token(self, token: str, expected_audience: str,
                           *, expected_resource_id: str | None = None,
                           expected_issuer: str | None = None) -> dict[str, Any] | None:
        """Verify a grant token and return its claims, or ``None``.

        Rejects malformed tokens, bad signatures, expired/not-yet-valid
        tokens, wrong audiences, revoked/expired grants, and grants whose
        stored fields no longer match the signed claims.
        """
        if not isinstance(token, str) or not expected_audience:
            return None
        parts = token.split(".")
        if len(parts) != 3 or parts[0] != TOKEN_PREFIX:
            return None
        try:
            payload_raw = _b64url_decode(parts[1])
            signature = _b64url_decode(parts[2])
        except ValueError:
            return None
        signing_input = f"{TOKEN_PREFIX}.{parts[1]}".encode("ascii")
        expected_mac = hmac.new(self._token_key, signing_input, hashlib.sha256).digest()
        if not hmac.compare_digest(signature, expected_mac):
            return None
        try:
            claims = json.loads(payload_raw)
        except (json.JSONDecodeError, UnicodeDecodeError):
            return None
        if not isinstance(claims, dict):
            return None
        if claims.get("ver") != TOKEN_VERSION or claims.get("profile") != TOKEN_PROFILE:
            return None
        now = time.time()
        try:
            issued_at = int(claims["iat"])
            expires_at = int(claims["exp"])
        except (KeyError, TypeError, ValueError):
            return None
        if issued_at > now + TOKEN_CLOCK_SKEW:
            return None
        if expires_at <= now:
            return None
        if expires_at - issued_at > TOKEN_MAX_TTL + TOKEN_CLOCK_SKEW:
            return None
        audience = claims.get("aud")
        if not isinstance(audience, str) or not hmac.compare_digest(
            audience, expected_audience
        ):
            return None
        if expected_issuer is not None:
            issuer = claims.get("iss")
            if not isinstance(issuer, str) or not hmac.compare_digest(
                issuer, expected_issuer
            ):
                return None
        grant_id = claims.get("grant_id")
        if not isinstance(grant_id, str) or not grant_id:
            return None
        grant = self._grants.get(grant_id)
        if grant is None or not grant.active:
            return None
        scope = claims.get("scope")
        if not isinstance(scope, list) or not all(isinstance(s, str) for s in scope):
            return None
        bindings = (
            ("grantor", grant.grantor_user_id),
            ("grantee", grant.grantee_user_id),
            ("resource_type", grant.resource_type),
            ("resource_id", grant.resource_id),
        )
        for claim_key, stored_value in bindings:
            claim_value = claims.get(claim_key)
            if not isinstance(claim_value, str) or not hmac.compare_digest(
                claim_value, str(stored_value)
            ):
                return None
        if sorted(scope) != sorted(grant.permissions):
            return None
        if expected_resource_id is not None and not hmac.compare_digest(
            grant.resource_id, expected_resource_id
        ):
            return None
        return claims

    def revoke_grant(self, grant_id: str) -> bool:
        grant = self._grants.get(grant_id)
        if not grant:
            return False
        grant.revoked = True
        self._save()
        log.info("Revoked share grant %s", grant_id)
        return True

    def get_grant(self, grant_id: str) -> ShareGrant | None:
        return self._grants.get(grant_id)

    def list_grants_for_user(self, user_id: str) -> list[ShareGrant]:
        """Grants where user is the grantee (things shared WITH them)."""
        return [g for g in self._grants.values()
                if g.grantee_user_id == user_id and g.active]

    def list_grants_from_user(self, user_id: str) -> list[ShareGrant]:
        """Grants where user is the grantor (things they are SHARING)."""
        return [g for g in self._grants.values()
                if g.grantor_user_id == user_id and g.active]

    def list_all_grants(self) -> list[ShareGrant]:
        return list(self._grants.values())

    def find_grant_by_alias(self, alias: str, grantee_user_id: str) -> ShareGrant | None:
        """Find a grant by its alias in the grantee's namespace."""
        for g in self._grants.values():
            if g.alias == alias and g.grantee_user_id == grantee_user_id and g.active:
                return g
        return None

    # ── Peer management ──────────────────────────────────────────────

    def add_peer(self, controller_id: str, owner_user_id: str,
                 name: str, host: str, port: int = 7380,
                 transport: str = "lan", api_origin: str = "") -> PeerController:
        if api_origin:
            api_origin = parse_https_origin(api_origin)
        peer = PeerController(
            id=controller_id,
            owner_user_id=owner_user_id,
            name=name,
            host=host,
            port=port,
            last_seen=time.time(),
            online=True,
            transport=transport,
            api_origin=api_origin,
        )
        self._peers[peer.id] = peer
        self._save()
        log.info("Added peer controller %s (%s) at %s:%d via %s",
                 name, controller_id, host, port, transport)
        return peer

    def remove_peer(self, controller_id: str) -> bool:
        peer = self._peers.pop(controller_id, None)
        if peer:
            self._save()
            log.info("Removed peer controller %s", controller_id)
            return True
        return False

    def get_peer(self, controller_id: str) -> PeerController | None:
        return self._peers.get(controller_id)

    def list_peers(self) -> list[PeerController]:
        return list(self._peers.values())

    def get_peer_for_user(self, user_id: str) -> PeerController | None:
        """Find the peer controller owned by a specific user."""
        for p in self._peers.values():
            if p.owner_user_id == user_id:
                return p
        return None

    def mark_peer_online(self, controller_id: str, host: str, port: int,
                         api_origin: str = "") -> PeerController | None:
        """Update a peer's address and mark it online. Returns the peer if found."""
        peer = self._peers.get(controller_id)
        if not peer:
            return None
        origin = parse_https_origin(api_origin) if api_origin else ""
        changed = (peer.host, peer.port, peer.api_origin) != (host, port, origin)
        peer.host = host
        peer.port = port
        peer.api_origin = origin
        peer.online = True
        peer.last_seen = time.time()
        if changed:
            self._save()
        return peer

    def mark_peer_offline(self, controller_id: str) -> PeerController | None:
        """Mark a peer as offline without removing it. Returns the peer if found."""
        peer = self._peers.get(controller_id)
        if not peer:
            return None
        if peer.online:
            peer.online = False
            log.info("Peer %s (%s) went offline", peer.name or peer.id, controller_id)
        return peer

    # ── Cross-user proxy ─────────────────────────────────────────────

    async def proxy_to_shared_service(self, grant: ShareGrant,
                                       request: Any) -> Any:
        """Proxy a request to a shared service on a peer controller.

        Flow:
          1. Find the peer controller for the grantor
          2. Forward the request to peer's service proxy
          3. Return the response

        For Connect relay: the peer's host is a relay address, but the
        HTTP proxy flow is identical — the WireGuard tunnel handles
        the transport transparently.
        """
        peer = self.get_peer_for_user(grant.grantor_user_id)
        if not peer or not peer.online:
            from fastapi.responses import Response
            return Response(status_code=502, content="Peer controller unreachable")

        # Fail closed: never fall back to the unauthenticated grant-id header.
        try:
            grant_token = self.issue_grant_token(grant, audience=peer.id)
        except Exception as e:
            log.warning("Cannot issue grant token for %s: %s", grant.id, e)
            from fastapi.responses import Response
            return Response(status_code=502,
                            content="Grant token unavailable; peer proxy denied")

        import httpx
        base_url = _peer_api_base_url(peer)
        target_url = (f"{base_url}"
                      f"/api/v1/services/proxy/{quote(grant.resource_id, safe='')}")
        try:
            async with httpx.AsyncClient(timeout=30.0) as client:
                body = await request.body()
                resp = await client.request(
                    method=request.method,
                    url=target_url,
                    content=body,
                    headers={"X-Ozma-Grant-Token": grant_token},
                )
                from fastapi.responses import Response
                return Response(
                    content=resp.content,
                    status_code=resp.status_code,
                )
        except Exception as e:
            from fastapi.responses import Response
            return Response(status_code=502, content=f"Peer proxy error: {e}")

    # ── Peer health monitoring ───────────────────────────────────────

    async def _peer_health_monitor(self) -> None:
        """Ping peer controllers every 30 seconds."""
        import httpx
        while True:
            await asyncio.sleep(30)
            for peer in list(self._peers.values()):
                try:
                    async with httpx.AsyncClient(timeout=5.0) as client:
                        resp = await client.get(
                            f"{_peer_api_base_url(peer)}/health"
                        )
                        was_online = peer.online
                        peer.online = resp.status_code == 200
                        peer.last_seen = time.time()
                        if not was_online and peer.online:
                            log.info("Peer %s is now online", peer.name)
                        elif was_online and not peer.online:
                            log.info("Peer %s is now offline", peer.name)
                except Exception:
                    if peer.online:
                        log.info("Peer %s is now offline", peer.name)
                    peer.online = False
