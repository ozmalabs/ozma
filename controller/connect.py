# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
Ozma Connect — account management and cloud service integration.

This is the client-side component of the Ozma Connect SaaS. It runs on
the controller and communicates with the Ozma Connect cloud service for:

  1. Account authentication (JWT-based)
  2. Relay coordination (WireGuard tunnel setup for remote access)
  3. Config backup (zero-knowledge encrypted)
  4. HTTPS subdomain provisioning

The open-source controller is fully functional without Connect.
All features work locally with no account, no cloud, no limits.
Connect adds cloud services: remote access, HTTPS, backups, AI proxy,
cloud storage. Metering for those services happens server-side at the
Connect API boundary — not in this client.
"""

from __future__ import annotations

import asyncio
import json
import logging
import time
from pathlib import Path
from uuid import UUID

log = logging.getLogger("ozma.connect")

CONNECT_API_BASE = "https://connect.ozma.dev"
CACHE_PATH = Path(__file__).parent / "connect_cache.json"

try:
    import nacl  # noqa: F401
    _HAS_NACL = True
except ImportError:
    _HAS_NACL = False


# ── Connect client ──────────────────────────────────────────────────────────

class OzmaConnect:
    """
    Client for the Ozma Connect cloud service.

    Handles authentication, relay coordination, config backup, and
    HTTPS subdomain management. No local feature gating — the
    open-source controller runs everything without limits.
    """

    def __init__(self, api_base: str = CONNECT_API_BASE) -> None:
        self._api_base = api_base.rstrip("/")
        self._token: str = ""
        self._refresh_token: str = ""
        self._refresh_attempted_token: str = ""
        self._refresh_lock = asyncio.Lock()
        self._machine_credential: str = ""
        self._account_id: str = ""
        self._tier: str = "free"
        self._authenticated = False
        self._offline_mode = False
        self._cache_valid_until: float = 0
        self._relay_controller_id: str = ""
        self._relay_config: dict | None = None
        self._node_remote_access: dict[str, dict] = {}
        self._last_api_status: int | None = None

    @property
    def authenticated(self) -> bool:
        return self._authenticated

    @property
    def tier(self) -> str:
        return self._tier

    @property
    def account_id(self) -> str:
        return self._account_id

    async def start(self) -> None:
        """Load cached auth."""
        self._load_cache()
        if self._refresh_token and not self._token:
            # Access tokens can expire while the controller is stopped. Rotate
            # the separately persisted refresh token before cloud operations.
            await self._refresh_session()
        log.info("Ozma Connect: tier=%s, authenticated=%s, offline=%s",
                 self._tier, self._authenticated, self._offline_mode)

    async def stop(self) -> None:
        self._save_cache()

    # ── Authentication ──────────────────────────────────────────────────────

    async def login(self, email: str, password: str) -> bool:
        """Authenticate with the Ozma Connect service."""
        result = await self._api_post("/api/v1/auth/login", {
            "email": email, "password": password,
        }, token="", retry_401=False)
        return self._accept_user_session(result)

    async def activate_invitation(
        self, code: str, email: str, password: str
    ) -> bool:
        """Redeem an invite and persist the issued user session."""
        result = await self._api_post(
            "/api/v1/auth/invitations/redeem",
            {
                "invitation_code": code,
                "email": email,
                "password": password,
            },
            token="",
            retry_401=False,
        )
        return self._accept_user_session(result)

    def _accept_user_session(self, result: dict | None) -> bool:
        """Persist the token pair returned by login or invitation redemption."""
        if result and result.get("access_token") and result.get("refresh_token"):
            self._token = result["access_token"]
            self._refresh_token = result["refresh_token"]
            self._refresh_attempted_token = ""
            self._account_id = str(result.get("user", {}).get("id", ""))
            self._tier = result.get("user", {}).get("plan", "free")
            self._authenticated = True
            self._offline_mode = False
            self._cache_valid_until = time.time() + 7 * 86400  # 7 days
            self._save_cache()
            user_email = result.get("user", {}).get("email", "")
            log.info("Ozma Connect: logged in as %s (tier: %s)", user_email, self._tier)
            return True
        return False

    async def get_billing_status(self) -> dict | None:
        """Return the authenticated alpha billing status stub."""
        return await self._api_get("/api/v1/billing/status")

    async def billing_checkout(self) -> dict | None:
        """Return the authenticated no-payment checkout stub."""
        return await self._api_request("POST", "/api/v1/billing/checkout")

    async def billing_portal(self) -> dict | None:
        """Return the authenticated no-payment portal stub."""
        return await self._api_request("POST", "/api/v1/billing/portal")

    async def login_with_token(self, token: str, refresh_token: str = "") -> bool:
        """Restore a bearer session using the current-session endpoint."""
        self._token = token
        self._refresh_token = refresh_token
        self._refresh_attempted_token = ""
        result = await self._api_get("/api/v1/auth/session")
        if result and result.get("user"):
            self._account_id = str(result["user"].get("id", ""))
            self._tier = result["user"].get("plan", "free")
            self._authenticated = True
            self._offline_mode = False
            self._cache_valid_until = time.time() + 7 * 86400
            self._save_cache()
            return True
        self._token = ""
        self._refresh_token = ""
        self._authenticated = False
        self._cache_valid_until = 0
        self._save_cache()
        return False

    def _clear_user_session(self) -> None:
        self._token = ""
        self._refresh_token = ""
        self._refresh_attempted_token = ""
        self._account_id = ""
        self._tier = "free"
        self._authenticated = False
        self._save_cache()

    async def logout_remote(self) -> None:
        """Revoke the current Connect session, then clear local user tokens."""
        token = self._token
        try:
            if token:
                await self._api_post(
                    "/api/v1/auth/logout", {}, token=token, retry_401=False
                )
        finally:
            self._clear_user_session()

    def logout(self) -> None:
        """Clear local session immediately and best-effort revoke it remotely."""
        token = self._token
        if token:
            try:
                loop = asyncio.get_running_loop()
            except RuntimeError:
                asyncio.run(self.logout_remote())
                return
            loop.create_task(
                self._api_post(
                    "/api/v1/auth/logout", {}, token=token, retry_401=False
                ),
                name="ozma-connect-logout",
            )
        self._clear_user_session()

    # ── Controller registration ──────────────────────────────────────────

    async def register_controller(
        self,
        name: str,
        wg_pubkey: str,
        ed25519_pubkey: str,
        version: str | None = None,
        zone_hint: str | None = None,
    ) -> dict | None:
        """
        Register this controller with Connect.

        Register with the user session and retain the returned machine
        credential for controller-only operations.
        """
        if not self._authenticated:
            return None

        result = await self._api_post("/api/v1/controllers", {
            "name": name,
            "wireguard_public_key": wg_pubkey,
            "signing_public_key": ed25519_pubkey,
            "version": version,
            "zone_hint": zone_hint,
        })
        if not result:
            return None
        return self._accept_controller_enrollment(result)

    # ── Relay-aware controller & node registration ───────────────────────

    async def register_controller_relay(
        self,
        name: str,
        wg_pubkey: str,
        ed25519_pubkey: str,
        version: str | None = None,
        zone_hint: str | None = None,
    ) -> dict | None:
        """Register this controller with Connect's relay infrastructure.

        Sends the WireGuard and Ed25519 public keys. Connect:
        1. Creates the controller record
        2. Provisions a WireGuard mesh on the nearest relay daemon
        3. Returns relay connection details and a machine credential

        The returned machine credential is persisted in the local cache with
        mode 0600 and is used only for controller-authenticated endpoints.

        Returns dict with: controller_id, machine_credential, relay_pubkey,
        relay_endpoint, mesh_ip, zone
        """
        return await self.register_controller(
            name=name,
            wg_pubkey=wg_pubkey,
            ed25519_pubkey=ed25519_pubkey,
            version=version,
            zone_hint=zone_hint,
        )

    def _accept_controller_enrollment(self, result: dict) -> dict | None:
        controller = result.get("controller")
        relay = result.get("relay")
        credential = result.get("machine_credential")
        if not isinstance(controller, dict) or not isinstance(relay, dict):
            return None
        controller_id = controller.get("id")
        if not controller_id or not credential:
            return None
        if not all(relay.get(key) for key in ("relay_pubkey", "relay_endpoint", "mesh_ip")):
            return None

        self._relay_controller_id = str(controller_id)
        self._machine_credential = str(credential)
        self._relay_config = {
            "relay_pubkey": relay["relay_pubkey"],
            "relay_endpoint": relay["relay_endpoint"],
            "mesh_ip": relay["mesh_ip"],
            "zone": relay.get("zone", ""),
        }
        self._save_cache()
        log.info(
            "Controller registered with Connect relay: id=%s zone=%s mesh_ip=%s",
            self._relay_controller_id,
            self._relay_config["zone"],
            self._relay_config["mesh_ip"],
        )
        # Preserve the typed API response and expose compatibility aliases to
        # existing controller-side callers.
        return {
            **result,
            "controller_id": self._relay_controller_id,
            **self._relay_config,
        }

    async def poll_relay_config(self) -> dict | None:
        """Fetch current relay config from Connect.

        Call this when WireGuard handshakes stop succeeding — the relay daemon
        may have restarted and generated a new keypair. Returns the updated
        relay_pubkey and relay_endpoint so the controller can reconfigure its
        WireGuard peer.

        Returns dict with: controller_id, relay_pubkey, relay_endpoint,
        mesh_ip, zone — or None if not registered / unreachable.
        """
        cid = getattr(self, "_relay_controller_id", None)
        if not cid:
            return None
        if not self._machine_credential:
            return None
        result = await self._api_get(
            f"/api/v1/controllers/{cid}/relay/config",
            token=self._machine_credential,
        )
        if result and result.get("relay_pubkey"):
            self._relay_config = {
                "relay_pubkey": result["relay_pubkey"],
                "relay_endpoint": result["relay_endpoint"],
                "mesh_ip": result["mesh_ip"],
                "zone": result.get("zone", ""),
            }
            self._save_cache()
            log.info("Relay config updated: pubkey=%s...  endpoint=%s",
                     result["relay_pubkey"][:12], result["relay_endpoint"])
        return result

    async def enroll_client_device(
        self,
        controller_id: str,
        registration_id: str,
        name: str,
        public_wg_key: str,
        platform: str,
        client_version: str,
    ) -> dict | None:
        """Enroll a remote device with a caller-persisted retry identity.

        The caller owns the private key and must persist ``registration_id``
        alongside it before calling this method, then reuse both after any
        ambiguous failure. This method only sends the public key and never
        generates, stores, or replaces private key material.
        """
        if not self._authenticated:
            return None
        try:
            parsed_registration_id = UUID(registration_id)
        except (AttributeError, TypeError, ValueError) as exc:
            raise ValueError("registration_id must be a UUID v4 string") from exc
        if parsed_registration_id.version != 4:
            raise ValueError("registration_id must be a UUID v4 string")
        return await self._api_post("/api/v1/devices", {
            "controller_id": controller_id,
            "registration_id": str(parsed_registration_id),
            "name": name,
            "public_key": public_wg_key,
            "platform": platform,
            "client_version": client_version,
        })

    async def revoke_client_device(self, device_id: str) -> bool:
        """Revoke an enrolled user device through the owner-scoped API."""
        if not self._authenticated:
            return False
        result = await self._api_delete(f"/api/v1/devices/{device_id}")
        return result is not None

    def sign_node_registration(
        self,
        node_wg_pubkey: str,
        ed25519_privkey_bytes: bytes,
    ) -> tuple[str, str]:
        """Produce a controller signature authorising a node to join this mesh.

        The relay daemon verifies this signature before adding the WireGuard
        peer, ensuring a compromised Connect cannot inject arbitrary nodes.

        Args:
            node_wg_pubkey:      base64-encoded WireGuard public key of the node
            ed25519_privkey_bytes: raw 32-byte Ed25519 private key (seed)

        Returns:
            (signature_b64, timestamp_iso)  — pass both to register_node_relay
        """
        import base64
        from datetime import datetime, timezone
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

        cid = getattr(self, "_relay_controller_id", "")
        timestamp = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        message = f"{node_wg_pubkey}:{cid}:{timestamp}".encode()

        privkey = Ed25519PrivateKey.from_private_bytes(ed25519_privkey_bytes)
        sig_bytes = privkey.sign(message)
        return base64.b64encode(sig_bytes).decode(), timestamp

    async def register_node_relay(
        self,
        name: str,
        node_wg_pubkey: str,
        controller_signature: str,
        timestamp: str,
    ) -> dict | None:
        """Register a node with Connect and add it to this controller's relay mesh.

        The controller_signature (from sign_node_registration) is verified by
        the relay daemon — Connect cannot add unauthorised peers to the mesh.

        Returns dict with: node_id, mesh_ip, relay_pubkey, relay_endpoint,
        controller_mesh_ip — or None on failure.
        """
        cid = getattr(self, "_relay_controller_id", None)
        if not cid:
            log.error("Cannot register node: controller not registered with Connect relay")
            return None

        if not self._machine_credential:
            log.error("Cannot register node: controller machine credential is missing")
            return None

        result = await self._api_post(
            f"/api/v1/controllers/{cid}/nodes",
            {
                "name": name,
                "wireguard_public_key": node_wg_pubkey,
                "timestamp": timestamp,
                "signature": controller_signature,
            },
            token=self._machine_credential,
        )
        if not result:
            return None

        node = result.get("node")
        remote_access = result.get("remote_access")
        if not isinstance(node, dict) or not isinstance(remote_access, dict):
            log.error("Connect node registration returned an incomplete response")
            return None
        node_id = node.get("id") or node.get("node_id")
        if not node_id:
            log.error("Connect node registration response omitted node ID")
            return None

        assigned_address = remote_access.get("assigned_address")
        allowed_routes = remote_access.get("allowed_routes") or []
        controller_mesh_ip = None
        if (
            isinstance(allowed_routes, list)
            and allowed_routes
            and isinstance(allowed_routes[0], str)
        ):
            try:
                import ipaddress
                controller_mesh_ip = str(
                    ipaddress.ip_interface(allowed_routes[0]).ip
                )
            except ValueError:
                log.warning("Connect returned an invalid node allowed route")

        # Keep the aliases consumed by controller setup while preserving the
        # nested Connect API response for callers that need its full shape.
        adapted = {
            **result,
            "node_id": str(node_id),
            "mesh_ip": assigned_address,
            "relay_pubkey": remote_access.get("relay_pubkey"),
            "relay_endpoint": remote_access.get("endpoint"),
            "controller_mesh_ip": controller_mesh_ip,
        }
        self._node_remote_access[str(node_id)] = {
            "mesh_ip": adapted["mesh_ip"],
            "relay_pubkey": adapted["relay_pubkey"],
            "relay_endpoint": adapted["relay_endpoint"],
            "controller_mesh_ip": adapted["controller_mesh_ip"],
            "remote_access": remote_access,
        }
        self._save_cache()
        if adapted["mesh_ip"] and adapted["relay_pubkey"] and adapted["relay_endpoint"]:
            log.info("Node registered with Connect relay: node_id=%s mesh_ip=%s",
                     adapted["node_id"], adapted["mesh_ip"])
        return adapted

    @property
    def relay_controller_id(self) -> str:
        return getattr(self, "_relay_controller_id", "")

    @property
    def relay_config(self) -> dict | None:
        return getattr(self, "_relay_config", None)

    # ── Config backup (zero-knowledge encrypted) ─────────────────────────

    async def backup_config(self, mesh_registry: dict, scenarios: list,
                             passphrase: str = "") -> bool:
        """
        Back up controller config to Ozma Connect cloud.

        The backup is encrypted client-side with the user's passphrase
        before upload. The Connect server stores only ciphertext — it
        cannot read the mesh CA private key or any sensitive data.
        Zero-knowledge: even Ozma Labs cannot decrypt the backup.

        Backed up:
          - Mesh CA keypair (encrypted)
          - Node certificates
          - Controller identity
          - Scenarios + bindings
          - Room correction profiles
          - Control surface config

        Restore: install ozma on new hardware → login to Connect →
        enter passphrase → config restores → all nodes re-pair
        automatically (same mesh CA = same trust).
        """
        if not self._authenticated:
            return False

        # Encrypt the backup payload with the passphrase
        payload = json.dumps({
            "mesh_registry": mesh_registry,
            "scenarios": scenarios,
            "backed_up_at": time.strftime("%Y-%m-%dT%H:%M:%SZ"),
        }).encode()

        if _HAS_NACL and passphrase:
            import nacl.pwhash, nacl.secret, nacl.utils
            salt = nacl.utils.random(16)
            key = nacl.pwhash.argon2id.kdf(
                32, passphrase.encode(), salt,
                opslimit=nacl.pwhash.argon2id.OPSLIMIT_MODERATE,
                memlimit=nacl.pwhash.argon2id.MEMLIMIT_MODERATE,
            )
            box = nacl.secret.SecretBox(key)
            encrypted = salt + box.encrypt(payload)
        else:
            # No encryption — development only
            encrypted = payload

        import base64
        result = await self._api_post("/backup/upload", {
            "encrypted_config": base64.b64encode(encrypted).decode(),
            "encrypted": bool(passphrase and _HAS_NACL),
        })
        if result and result.get("ok"):
            log.info("Config backed up to Ozma Connect (encrypted=%s)",
                     bool(passphrase))
            return True
        return False

    async def restore_config(self, passphrase: str = "") -> dict | None:
        """
        Restore controller config from Ozma Connect cloud.

        Returns the decrypted config dict, or None on failure.
        """
        if not self._authenticated:
            return None

        result = await self._api_get("/backup/latest")
        if not result or not result.get("encrypted_config"):
            log.info("No backup found on Ozma Connect")
            return None

        import base64
        encrypted = base64.b64decode(result["encrypted_config"])

        if result.get("encrypted") and passphrase and _HAS_NACL:
            import nacl.pwhash, nacl.secret
            salt = encrypted[:16]
            key = nacl.pwhash.argon2id.kdf(
                32, passphrase.encode(), salt,
                opslimit=nacl.pwhash.argon2id.OPSLIMIT_MODERATE,
                memlimit=nacl.pwhash.argon2id.MEMLIMIT_MODERATE,
            )
            box = nacl.secret.SecretBox(key)
            try:
                payload = box.decrypt(encrypted[16:])
            except Exception:
                log.error("Backup decryption failed — wrong passphrase?")
                return None
        else:
            payload = encrypted

        config = json.loads(payload)
        log.info("Config restored from Ozma Connect (backed up: %s)",
                 config.get("backed_up_at", "unknown"))
        return config

    # ── Relay coordination ──────────────────────────────────────────────────

    async def get_relay_config(self) -> dict | None:
        """Get WireGuard relay configuration for remote access."""
        return await self.poll_relay_config()

    async def register_for_relay(self, mesh_public_key: bytes) -> dict | None:
        """Register this controller's mesh public key with the relay."""
        if not self._authenticated:
            return None
        result = await self._api_post("/relay/register", {
            "mesh_public_key": mesh_public_key.hex(),
        })
        return result

    # ── Subdomain & certificate management ─────────────────────────────────

    async def claim_subdomain(self, username: str) -> str | None:
        """Claim a Connect subdomain for the user (e.g. alice → alice.c.ozma.dev).

        Returns the full domain on success, None on failure.
        """
        if not self._authenticated:
            return None
        result = await self._api_post("/domains/claim", {"username": username})
        if result and result.get("domain"):
            log.info("Claimed Connect subdomain: %s", result["domain"])
            return result["domain"]
        return None

    async def request_dns_challenge(self, subdomain: str,
                                     challenge_token: str,
                                     challenge_value: str) -> bool:
        """Ask Connect to set a DNS-01 challenge TXT record.

        Connect controls the ozma.dev DNS zone and sets::

            _acme-challenge.{subdomain}.c.ozma.dev  TXT  {challenge_value}

        The controller then completes the ACME exchange with Let's Encrypt
        directly.  The TLS private key never leaves the controller.
        """
        if not self._authenticated:
            return False
        result = await self._api_post("/domains/dns-challenge", {
            "subdomain": subdomain,
            "token": challenge_token,
            "value": challenge_value,
        })
        return bool(result and result.get("ok"))

    async def provision_external_subdomain(self, subdomain: str,
                                            username: str) -> str | None:
        """Provision an external subdomain (e.g. jellyfin.alice.e.ozma.dev).

        Returns the full external domain on success, None on failure.
        """
        if not self._authenticated:
            return None
        result = await self._api_post("/domains/external", {
            "subdomain": subdomain,
            "username": username,
        })
        if result and result.get("domain"):
            log.info("Provisioned external subdomain: %s", result["domain"])
            return result["domain"]
        return None

    # ── Sharing grant sync ─────────────────────────────────────────────────

    async def sync_grants(self, grants: list[dict]) -> list[dict]:
        """Push local share grants to Connect, receive remote grants.

        Returns a list of grants from other users sharing with us.
        """
        if not self._authenticated:
            return []
        result = await self._api_post("/shares/sync", {"grants": grants})
        return result.get("remote_grants", []) if result else []

    async def get_grant_token(self, grant_id: str) -> str | None:
        """Get a Connect-signed JWT for a share grant (used in relay auth)."""
        if not self._authenticated:
            return None
        result = await self._api_get(f"/shares/{grant_id}/token")
        return result.get("token") if result else None

    # ── Phone mic compensation database ─────────────────────────────────────

    MIC_CURVES_CACHE_PATH = Path(__file__).parent / "mic_curves_cache.json"
    MIC_CURVES_TTL = 86400.0  # 24 hours

    async def submit_mic_measurement(
        self,
        phone_model: str,
        raw_response: list[tuple[float, float]],
        correction_applied: list[tuple[float, float]],
        target_curve: str = "harman",
        snr_estimate: float = 0.0,
        mic_type: str = "phone",
        mic_model: str = "",
    ) -> dict | None:
        """
        Submit a mic frequency response measurement to Connect's crowdsourced
        database.  Supports phone, USB, and XLR-via-interface mics.

        Only called when telemetry is enabled (caller's responsibility to check).
        Fire-and-forget: silently returns None on failure.
        """
        if not self._authenticated:
            return None
        return await self._api_post("/mic-curves/submit", {
            "controller_id": self._account_id or "unknown",
            "phone_model": phone_model,
            "raw_response": [list(p) for p in raw_response],
            "correction_applied": [list(p) for p in correction_applied],
            "target_curve": target_curve,
            "snr_estimate": snr_estimate,
            "mic_type": mic_type,
            "mic_model": mic_model,
        })

    async def get_mic_curves(self) -> dict | None:
        """
        Pull the latest aggregated mic compensation curves from Connect.

        Returns the full response dict from Connect (may contain nested
        "phone" and "usb" sections), or None on failure.
        Caches locally in mic_curves_cache.json with 24h TTL.
        """
        cache_path = self.MIC_CURVES_CACHE_PATH
        # Try local cache first
        if cache_path.exists():
            try:
                cached = json.loads(cache_path.read_text())
                if time.time() - cached.get("fetched_at", 0) < self.MIC_CURVES_TTL:
                    return cached.get("curves")
            except Exception:
                pass

        # Fetch from Connect (no auth required for GET /mic-curves)
        result = await self._api_get_public("/mic-curves")
        if not result:
            # Return cached data even if stale rather than nothing
            if cache_path.exists():
                try:
                    cached = json.loads(cache_path.read_text())
                    return cached.get("curves")
                except Exception:
                    pass
            return None

        # The response has a "curves" key which may be nested {"phone": ..., "usb": ...}
        # or legacy flat {"model": ...}. Return as-is; update_mic_curves handles both.
        curves = result.get("curves", result)

        # Persist to local cache
        try:
            cache_path.write_text(json.dumps({
                "fetched_at": time.time(),
                "curves": curves,
            }, indent=2))
        except Exception as e:
            log.debug("Failed to cache mic curves: %s", e)

        return curves

    # ── Business continuity failover ────────────────────────────────────────

    async def send_failover_heartbeat(self, mode: str, origin_controller_id: str | None = None) -> bool:
        """Enhanced heartbeat that includes failover mode.

        Connect uses this to detect outages (missed heartbeats) and to know
        when a virtual controller is standing in for a local one.
        """
        if not self._authenticated:
            return False
        result = await self._api_post("/failover/heartbeat", {
            "mode": mode,
            "origin_controller_id": origin_controller_id,
            "timestamp": time.time(),
        })
        return bool(result and result.get("ok"))

    async def check_failover_status(self) -> dict | None:
        """Poll Connect for current failover state.

        Returns a dict with:
          state: "normal" | "outage_detected" | "failover_pending" |
                 "failover_active" | "recovery_ready" | "local_recovered"
          backup_label: human-readable backup timestamp (e.g. "today at 14:32")
          backup_timestamp: unix timestamp of the backup
          free_days_remaining: float
          accept_url: URL for user to accept the offer (deeplink into mobile app)
          virtual_url: URL of the active virtual controller (if failover_active)
        """
        if not self._authenticated:
            return None
        return await self._api_get("/failover/status")

    async def accept_failover(self) -> dict | None:
        """User accepts the virtual controller offer.

        Connect activates the pre-warmed virtual controller, updates DNS so
        the existing subdomain points there, and notifies nodes via the relay
        to reconnect to the virtual controller.

        Returns: {ok, virtual_url, free_days, free_until}
        """
        if not self._authenticated:
            return None
        return await self._api_post("/failover/accept", {})

    async def decline_failover(self) -> dict | None:
        """User declines the offer. Connect marks it declined — no further nudges."""
        if not self._authenticated:
            return None
        return await self._api_post("/failover/decline", {})

    async def push_sync_delta(self, delta: dict) -> bool:
        """Virtual controller pushes its state delta to Connect for local to pull.

        The delta contains changes made while the local was offline:
        scenarios, node configs, bindings. Stored transiently (48h TTL).
        """
        if not self._authenticated:
            return False
        result = await self._api_post("/failover/sync", {"delta": delta})
        return bool(result and result.get("ok"))

    async def pull_sync_delta(self) -> dict | None:
        """Local controller pulls the state delta from Connect after coming back.

        Returns the delta dict, or None if nothing available.
        """
        if not self._authenticated:
            return None
        return await self._api_get("/failover/sync")

    async def signal_handoff_complete(self, origin_controller_id: str | None = None) -> bool:
        """Signal Connect that the handoff is complete.

        Called by both sides:
        - Virtual: after pushing delta, signals it's ready to shut down
        - Local: after applying delta, confirms it's primary again
        """
        if not self._authenticated:
            return False
        result = await self._api_post("/failover/handoff", {
            "origin_controller_id": origin_controller_id,
        })
        return bool(result and result.get("ok"))

    async def get_auth_token(self) -> str:
        """Return the current Connect auth token for use in outgoing requests."""
        return self._token

    # ── Ozma Connect Cloud Storage ──────────────────────────────────────────

    @staticmethod
    def _clean_storage_key(key: str) -> str:
        clean = (key or "").strip().lstrip("/")
        if not clean or "\x00" in clean or "\\" in clean or ".." in clean.split("/"):
            raise ValueError(f"invalid storage key: {key!r}")
        return clean

    async def get_storage_quota(self) -> dict | None:
        """Fetch account storage quota and usage from Ozma Connect."""
        if not self._authenticated:
            return None
        return await self._api_get("/storage/quota")

    async def list_storage_objects(self, prefix: str = "", limit: int = 200) -> list[dict]:
        """List stored objects under an optional key prefix."""
        if not self._authenticated:
            return []
        import urllib.parse

        qs = urllib.parse.urlencode({"prefix": prefix, "limit": max(1, min(int(limit), 1000))})
        result = await self._api_get(f"/storage/objects?{qs}")
        if not result:
            return []
        objects = result.get("objects", [])
        return list(objects) if isinstance(objects, list) else []

    async def upload_storage_object(
        self,
        key: str,
        data: bytes,
        *,
        content_type: str = "application/octet-stream",
        passphrase: str = "",
    ) -> dict | None:
        """Upload an object to Ozma Connect cloud storage (with optional client-side encryption)."""
        if not self._authenticated:
            return None
        import base64
        import hashlib

        clean_key = self._clean_storage_key(key)
        plaintext_sha256 = hashlib.sha256(data).hexdigest()
        payload_bytes = data
        encrypted = False
        if _HAS_NACL and passphrase:
            import nacl.pwhash
            import nacl.secret
            import nacl.utils

            salt = nacl.utils.random(16)
            secret_key = nacl.pwhash.argon2id.kdf(
                32,
                passphrase.encode(),
                salt,
                opslimit=nacl.pwhash.argon2id.OPSLIMIT_MODERATE,
                memlimit=nacl.pwhash.argon2id.MEMLIMIT_MODERATE,
            )
            box = nacl.secret.SecretBox(secret_key)
            payload_bytes = salt + box.encrypt(data)
            encrypted = True

        return await self._api_post(
            "/storage/objects",
            {
                "key": clean_key,
                "content_type": content_type,
                "size": len(data),
                "sha256": plaintext_sha256,
                "encrypted": encrypted,
                "data_b64": base64.b64encode(payload_bytes).decode(),
            },
        )

    async def download_storage_object(
        self,
        key: str,
        *,
        passphrase: str = "",
    ) -> bytes | None:
        """Download (and optionally decrypt) an object from Ozma Connect cloud storage."""
        if not self._authenticated:
            return None
        import base64
        import urllib.parse

        clean_key = self._clean_storage_key(key)
        encoded = urllib.parse.quote(clean_key, safe="/")
        result = await self._api_get(f"/storage/objects/{encoded}")
        if not result or "data_b64" not in result:
            return None
        raw = base64.b64decode(result["data_b64"])
        if result.get("encrypted"):
            if not passphrase or not _HAS_NACL:
                return None
            import nacl.pwhash
            import nacl.secret

            salt = raw[:16]
            ciphertext = raw[16:]
            secret_key = nacl.pwhash.argon2id.kdf(
                32,
                passphrase.encode(),
                salt,
                opslimit=nacl.pwhash.argon2id.OPSLIMIT_MODERATE,
                memlimit=nacl.pwhash.argon2id.MEMLIMIT_MODERATE,
            )
            box = nacl.secret.SecretBox(secret_key)
            return bytes(box.decrypt(ciphertext))
        return raw

    async def delete_storage_object(self, key: str) -> bool:
        """Delete an object from Ozma Connect cloud storage."""
        if not self._authenticated:
            return False
        import urllib.parse

        clean_key = self._clean_storage_key(key)
        encoded = urllib.parse.quote(clean_key, safe="/")
        result = await self._api_delete(f"/storage/objects/{encoded}")
        return bool(result and result.get("ok"))

    async def create_storage_presigned_url(
        self,
        key: str,
        *,
        ttl_seconds: int = 3600,
        method: str = "GET",
    ) -> dict | None:
        """Request a short-lived presigned URL for an Ozma Connect storage object."""
        if not self._authenticated:
            return None
        clean_key = self._clean_storage_key(key)
        return await self._api_post(
            "/storage/presign",
            {
                "key": clean_key,
                "ttl_seconds": max(1, min(int(ttl_seconds), 7 * 24 * 3600)),
                "method": method.upper(),
            },
        )

    # ── Ozma Connect App Catalog ────────────────────────────────────────────

    async def publish_app(self, app_manifest: dict) -> dict | None:
        """Publish a user-authored Ozma App composition to Ozma Connect."""
        if not self._authenticated:
            return None
        return await self._api_post("/apps/publish", {"app": app_manifest})

    async def list_connect_apps(self, category: str = "") -> list[dict]:
        """List apps available in the Ozma Connect catalog."""
        if not self._authenticated:
            return []
        import urllib.parse

        qs = urllib.parse.urlencode({"category": category})
        result = await self._api_get(f"/apps/catalog?{qs}")
        if not result:
            return []
        apps = result.get("apps", [])
        return list(apps) if isinstance(apps, list) else []

    async def fetch_connect_app(self, connect_app_id: str) -> dict | None:
        """Fetch an app definition from Ozma Connect by ID."""
        if not self._authenticated:
            return None
        import urllib.parse

        encoded = urllib.parse.quote(connect_app_id.strip(), safe="")
        result = await self._api_get(f"/apps/catalog/{encoded}")
        if not result:
            return None
        return result.get("app") or result

    # ── API helpers ─────────────────────────────────────────────────────────

    async def _api_get_public(self, path: str) -> dict | None:
        """Unauthenticated GET — used for public endpoints like /mic-curves."""
        import urllib.request
        try:
            loop = asyncio.get_running_loop()
            def _fetch():
                req = urllib.request.Request(f"{self._api_base}{path}")
                with urllib.request.urlopen(req, timeout=10) as r:
                    return json.loads(r.read())
            return await loop.run_in_executor(None, _fetch)
        except Exception:
            return None

    async def _api_get(self, path: str, token: str | None = None) -> dict | None:
        return await self._api_request("GET", path, token=token)

    async def _api_post(
        self,
        path: str,
        body: dict,
        token: str | None = None,
        retry_401: bool = True,
    ) -> dict | None:
        return await self._api_request(
            "POST", path, body=body, token=token, retry_401=retry_401
        )

    async def _api_delete(self, path: str, token: str | None = None) -> dict | None:
        return await self._api_request("DELETE", path, token=token)

    async def _api_request(
        self,
        method: str,
        path: str,
        body: dict | None = None,
        token: str | None = None,
        retry_401: bool = True,
    ) -> dict | None:
        """Make one request, refreshing a user session once after HTTP 401."""
        import urllib.error
        import urllib.request

        request_token = self._token if token is None else token
        try:
            loop = asyncio.get_running_loop()

            def _send():
                payload = json.dumps(body).encode() if body is not None else None
                headers = {}
                if payload is not None:
                    headers["Content-Type"] = "application/json"
                if request_token:
                    headers["Authorization"] = f"Bearer {request_token}"
                req = urllib.request.Request(
                    f"{self._api_base}{path}",
                    data=payload,
                    headers=headers,
                    method=method,
                )
                with urllib.request.urlopen(req, timeout=10) as response:
                    raw = response.read()
                    return response.status, json.loads(raw) if raw else {}

            self._last_api_status, result = await loop.run_in_executor(None, _send)
            self._offline_mode = False
            return result if isinstance(result, dict) else None
        except urllib.error.HTTPError as exc:
            self._last_api_status = exc.code
            self._offline_mode = False
            if (
                exc.code == 401
                and retry_401
                and token is None
                and request_token
                and self._refresh_token
                and await self._refresh_session(rejected_access_token=request_token)
            ):
                return await self._api_request(
                    method, path, body=body, token=None, retry_401=False
                )
            return None
        except Exception:
            self._last_api_status = None
            self._offline_mode = True
            return None

    async def _refresh_session(
        self, rejected_access_token: str | None = None
    ) -> bool:
        """Rotate refresh token; called once after an authenticated 401."""
        async with self._refresh_lock:
            # Concurrent 401s must share the first refresh. Connect rotates
            # refresh tokens once and treats reuse as a session compromise.
            if (
                rejected_access_token
                and self._token
                and self._token != rejected_access_token
            ):
                return True
            if not self._refresh_token:
                return False
            if self._refresh_attempted_token == self._refresh_token:
                return False
            # A refresh token is one-use. Do not retry an ambiguous network
            # failure with the same token: the server may already have rotated it.
            self._refresh_attempted_token = self._refresh_token
            result = await self._api_post(
                "/api/v1/auth/refresh",
                {"refresh_token": self._refresh_token},
                token="",
                retry_401=False,
            )
            if result and result.get("access_token") and result.get("refresh_token"):
                self._token = result["access_token"]
                self._refresh_token = result["refresh_token"]
                self._refresh_attempted_token = ""
                user = result.get("user") or {}
                if user.get("id"):
                    self._account_id = str(user["id"])
                if user.get("plan"):
                    self._tier = str(user["plan"])
                self._authenticated = True
                self._cache_valid_until = time.time() + 7 * 86400
                self._save_cache()
                return True
            # The server may have consumed the one-use token even if the
            # response was lost or malformed. Never persist/replay it, and do
            # not advertise the access token as an authenticated session.
            self._clear_user_session()
            return False

    # ── Cache ───────────────────────────────────────────────────────────────

    def _load_cache(self) -> None:
        if CACHE_PATH.exists():
            try:
                import os
                # Refuse to load secrets if their permissions cannot be
                # restricted; check before reading token contents.
                os.chmod(CACHE_PATH, 0o600)
                data = json.loads(CACHE_PATH.read_text())
                self._refresh_token = data.get("refresh_token", "")
                self._account_id = data.get("account_id", "")
                self._tier = data.get("tier", "free")
                if data.get("valid_until", 0) > time.time():
                    self._token = data.get("access_token", data.get("token", ""))
                    self._authenticated = bool(self._token)
                    self._cache_valid_until = data["valid_until"]
                    self._offline_mode = True  # using cache = offline
                # Relay config survives token expiry
                if data.get("relay_controller_id"):
                    self._relay_controller_id = data["relay_controller_id"]
                if data.get("machine_credential"):
                    self._machine_credential = data["machine_credential"]
                if data.get("relay_config"):
                    self._relay_config = data["relay_config"]
                node_access = data.get("node_remote_access", {})
                self._node_remote_access = (
                    node_access if isinstance(node_access, dict) else {}
                )
            except Exception:
                pass

    def _save_cache(self) -> None:
        data = {
            "tier": self._tier,
            "account_id": self._account_id,
            "access_token": self._token,
            "refresh_token": self._refresh_token,
            "valid_until": self._cache_valid_until,
            "relay_controller_id": getattr(self, "_relay_controller_id", ""),
            "machine_credential": self._machine_credential,
            "relay_config": getattr(self, "_relay_config", None),
            "node_remote_access": self._node_remote_access,
        }
        try:
            import os
            import tempfile
            CACHE_PATH.parent.mkdir(parents=True, exist_ok=True)
            fd, temp_path = tempfile.mkstemp(
                prefix=f".{CACHE_PATH.name}.", dir=str(CACHE_PATH.parent)
            )
            try:
                os.fchmod(fd, 0o600)
                with os.fdopen(fd, "w", encoding="utf-8") as cache_file:
                    cache_file.write(json.dumps(data, indent=2))
                    cache_file.flush()
                    os.fsync(cache_file.fileno())
                os.replace(temp_path, CACHE_PATH)
                os.chmod(CACHE_PATH, 0o600)
            except Exception:
                try:
                    os.close(fd)
                except OSError:
                    pass
                try:
                    os.unlink(temp_path)
                except OSError:
                    pass
                raise
        except Exception:
            pass

    # ── Status ──────────────────────────────────────────────────────────────

    def status(self) -> dict:
        return {
            "authenticated": self._authenticated,
            "offline_mode": self._offline_mode,
            "tier": self._tier,
            "account_id": self._account_id,
        }
