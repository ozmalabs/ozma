# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
API authentication — JWT bearer tokens signed with a dedicated Ed25519 key.

Implements the control plane auth model from docs/security.md:

  - Human/application clients authenticate with a bearer token (JWT)
  - JWTs are signed with ``controller-jwt.key``, purpose-separated from the
    mesh CA and mesh controller identity keys
  - WireGuard-sourced requests (10.200.x.x or ULA fdXX::/48) bypass token requirements
  - Scopes: read, write, admin

On first run with no password configured, a random admin password is generated
and printed to the console.
"""

from __future__ import annotations

import base64
import ipaddress
import json
import logging
import os
import re
import secrets
import time
from dataclasses import dataclass, field
from pathlib import Path

from nacl.bindings import crypto_core_ed25519_is_valid_point
from nacl.exceptions import InvalidkeyError
from nacl.pwhash import argon2id

from key_at_rest import (
    DEFAULT_STATE_DIR, JWT_KEY_FILENAME, JWT_KEY_PURPOSE, MASTER_KEY_FILENAME,
    KeyAtRestError, MasterKey, decrypt_private_key, encrypt_private_key,
    is_envelope, load_master_key, read_private_file, write_private_file,
)
from transport import IdentityKeyPair

log = logging.getLogger("ozma.auth")

# Scopes
SCOPE_READ = "read"
SCOPE_WRITE = "write"
SCOPE_ADMIN = "admin"
ALL_SCOPES = [SCOPE_READ, SCOPE_WRITE, SCOPE_ADMIN]
MEDIA_CONTENT_AUDIENCE = "ozma-media-content"


@dataclass
class AuthConfig:
    enabled: bool = True
    password_hash: str = ""                         # Argon2id hash (stored in config/env)
    jwt_expiry_seconds: int = 86400                 # 24 hours
    wireguard_bypass_subnets: list[str] = field(
        default_factory=lambda: ["10.200.0.0/16"]
    )

    def _parsed_subnets(self) -> list[ipaddress.IPv4Network | ipaddress.IPv6Network]:
        return [ipaddress.ip_network(s, strict=False) for s in self.wireguard_bypass_subnets]


@dataclass(frozen=True)
class AuthContext:
    """Injected into request state after auth middleware runs."""
    authenticated: bool
    scopes: list[str]
    source_ip: str
    auth_method: str   # "jwt", "wireguard", "none"
    user_id: str = ""  # UUID of the authenticated user (empty for legacy/wireguard)


# ── Password hashing ──────────────────────────────────────────────────────

# The PHC record identifies the algorithm, revision, and cost profile. Pin the
# complete profile so stored records cannot select an unbounded verifier cost.
_PASSWORD_MEMORY_KIB = 65_536
_PASSWORD_PASSES = 3
_PASSWORD_RECORD = re.compile(
    rf"\$argon2id\$v=19\$m={_PASSWORD_MEMORY_KIB},t={_PASSWORD_PASSES},p=1"
    r"\$[A-Za-z0-9+/]{22}\$[A-Za-z0-9+/]{43}"
)


def hash_password(password: str) -> str:
    """Hash a password with Argon2id. Returns a string safe for JSON/env storage."""
    return argon2id.str(
        password.encode(),
        opslimit=_PASSWORD_PASSES,
        memlimit=_PASSWORD_MEMORY_KIB * 1024,
    ).decode("ascii")


def verify_password(password: str, stored_hash: str) -> bool:
    """Verify a password against a stored hash."""
    if not _PASSWORD_RECORD.fullmatch(stored_hash):
        return False
    try:
        return argon2id.verify(stored_hash.encode("ascii"), password.encode())
    except InvalidkeyError:
        return False


def generate_admin_password() -> str:
    """Generate a random admin password for first-run setup."""
    return secrets.token_urlsafe(16)


# ── JWT (Ed25519-signed) ──────────────────────────────────────────────────

ENV_JWT_KEY_FILE = "OZMA_JWT_KEY_FILE"
DEFAULT_JWT_KEY_FILE = DEFAULT_STATE_DIR / JWT_KEY_FILENAME


def jwt_key_path() -> Path:
    """Return the dedicated JWT signing key path (env override or state dir)."""
    configured = os.environ.get(ENV_JWT_KEY_FILE, "").strip()
    return Path(configured).expanduser() if configured else DEFAULT_JWT_KEY_FILE


def load_jwt_keypair(
    path: Path | str | None = None,
    *,
    master_key_path: Path | str | None = None,
    create_if_missing: bool = True,
) -> IdentityKeyPair:
    """Load or create the dedicated JWT/OIDC signing key.

    New keys are stored as an AES-256-GCM envelope under the controller master
    key (see ``key_at_rest``).  A raw 32-byte Ed25519 seed or 64-byte libsodium
    secret key provisioned by the operator is also accepted, provided the file
    is mode ``0600`` and not a symlink.

    Pass create_if_missing=False for read-only validation. By default a
    missing key is generated on first use. Tokens signed by the previous
    (mesh identity) key then fail verification; this is logged explicitly.
    """
    key_path = Path(path).expanduser() if path is not None else jwt_key_path()
    master_path = (
        Path(master_key_path).expanduser() if master_key_path is not None
        else DEFAULT_STATE_DIR / MASTER_KEY_FILENAME
    )
    master: MasterKey | None = None

    if os.path.lexists(key_path):
        raw = read_private_file(key_path)
        try:
            parsed = json.loads(raw)
        except (UnicodeDecodeError, json.JSONDecodeError):
            parsed = None
        if is_envelope(parsed):
            master = load_master_key(master_path, create_if_missing=False)
            secret = decrypt_private_key(parsed, JWT_KEY_PURPOSE, master)
            return _jwt_keypair_from_secret(secret, key_path)
        if isinstance(parsed, dict):
            raise KeyAtRestError(
                f"{key_path} contains an unrecognised key envelope"
            )
        return _jwt_keypair_from_secret(raw, key_path)

    if not create_if_missing:
        raise KeyAtRestError("Expected signing key is missing")
    master = load_master_key(master_path, create_if_missing=True)
    seed = os.urandom(32)
    envelope = encrypt_private_key(seed, JWT_KEY_PURPOSE, master)
    write_private_file(
        key_path,
        json.dumps(envelope, sort_keys=True).encode("utf-8"),
    )
    log.warning(
        "Generated new controller JWT signing key at %s — JWTs signed with "
        "any previous key are now invalid",
        key_path,
    )
    return IdentityKeyPair.from_seed(seed)


def _jwt_keypair_from_secret(secret: bytes, path: Path) -> IdentityKeyPair:
    if len(secret) == 32:
        return IdentityKeyPair.from_seed(secret)
    if len(secret) == 64:
        return IdentityKeyPair.from_private_bytes(secret)
    raise KeyAtRestError(
        f"{path} must contain a 32-byte Ed25519 seed or 64-byte secret key"
    )


def _b64url_encode(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def _b64url_decode(s: str) -> bytes:
    padded = s + "=" * (4 - len(s) % 4)
    return base64.urlsafe_b64decode(padded)


def create_jwt(keypair: IdentityKeyPair, scopes: list[str],
               expiry_seconds: int = 86400, subject: str = "admin",
               audience: str | None = None,
               issuer: str | None = None,
               extra_claims: dict | None = None) -> str:
    """
    Create a JWT signed with Ed25519.

    Args:
        keypair: The Ed25519 keypair for signing
        scopes: List of scopes (read, write, admin)
        expiry_seconds: Token expiry time in seconds
        subject: The subject of the token (user ID or "admin")
        audience: Optional audience claim (aud)
        issuer: Optional issuer claim (iss)
        extra_claims: Optional non-reserved claims to bind the token

    Returns:
        The signed JWT token string
    """
    header = {"alg": "EdDSA", "typ": "JWT"}
    now = int(time.time())
    payload = {
        "sub": subject,
        "scopes": scopes,
        "iat": now,
        "exp": now + expiry_seconds,
    }
    # Add optional claims
    if audience is not None:
        payload["aud"] = audience
    if issuer is not None:
        payload["iss"] = issuer
    if extra_claims is not None:
        if not isinstance(extra_claims, dict):
            raise ValueError("extra_claims must be a mapping")
        reserved = {"sub", "scopes", "iat", "exp", "aud", "iss"}
        for key, value in extra_claims.items():
            if not isinstance(key, str) or not key or key in reserved:
                raise ValueError("extra_claims cannot override reserved JWT claims")
            payload[key] = value
    header_b64 = _b64url_encode(json.dumps(header, separators=(",", ":")).encode())
    payload_b64 = _b64url_encode(json.dumps(payload, separators=(",", ":")).encode())
    signing_input = f"{header_b64}.{payload_b64}".encode()
    signature = keypair.sign(signing_input)
    sig_b64 = _b64url_encode(signature)
    return f"{header_b64}.{payload_b64}.{sig_b64}"


def verify_jwt(token: str, public_key: bytes,
               expected_audience: str | None = None,
               expected_issuer: str | None = None) -> dict | None:
    """
    Verify a JWT and return its claims, or None if invalid.

    Checks: signature (Ed25519), expiry, required fields, and optionally
    audience and issuer claims if provided.

    Args:
        token: The JWT token string
        public_key: The Ed25519 public key for signature verification
        expected_audience: Optional expected audience claim (aud)
        expected_issuer: Optional expected issuer claim (iss)

    Returns:
        The payload dict if valid, None if invalid
    """
    parts = token.split(".")
    if len(parts) != 3:
        return None
    header_b64, payload_b64, sig_b64 = parts
    try:
        header = json.loads(_b64url_decode(header_b64))
        if header.get("alg") != "EdDSA":
            return None
        signing_input = f"{header_b64}.{payload_b64}".encode()
        signature = _b64url_decode(sig_b64)
        if not IdentityKeyPair.verify(signing_input, signature, public_key):
            return None
        payload = json.loads(_b64url_decode(payload_b64))
        if payload.get("exp", 0) < time.time():
            return None
        if "sub" not in payload or "scopes" not in payload:
            return None

        # Validate audience if expected
        payload_audience = payload.get("aud")
        designates_media = payload_audience == MEDIA_CONTENT_AUDIENCE or (
            isinstance(payload_audience, list)
            and MEDIA_CONTENT_AUDIENCE in payload_audience
        )
        if designates_media and expected_audience != MEDIA_CONTENT_AUDIENCE:
            # Media content tickets are scoped cookie credentials only. Never
            # accept them as bearer/WebSocket/session or other-audience API
            # credentials, even when the audience list includes another value.
            return None
        if expected_audience is not None:
            if isinstance(payload_audience, list):
                if expected_audience not in payload_audience:
                    return None
            elif payload_audience != expected_audience:
                return None

        # Validate issuer if expected
        if expected_issuer is not None:
            payload_issuer = payload.get("iss")
            if payload_issuer != expected_issuer:
                return None

        return payload
    except Exception:
        return None


class MediaTicketAuthority:
    """Select media keys once at startup; overlap applies only to cookie verification."""

    def __init__(self, controller_key, keypair: IdentityKeyPair | None,
                 public_key: bytes | None, previous_public_key: bytes | None):
        login_key = controller_key.public_key if controller_key else None
        if keypair is None and public_key is None and previous_public_key is None:
            self.signer = controller_key
            self.public_keys = (login_key,) if login_key else ()
            return

        self.signer = None
        if keypair is not None:
            if public_key is not None:
                raise ValueError("Specify a media ticket keypair or a verification key, not both")
            private = getattr(keypair, 'private_key', None)
            if type(private) is not bytes or len(private) != 64:
                raise ValueError("Invalid media ticket private key")
            # Reconstruct from seed: the stored public half must also match.
            signer = IdentityKeyPair.from_seed(private[:32])
            public_key = getattr(keypair, 'public_key', None)
            if signer.private_key != private or signer.public_key != public_key:
                raise ValueError("Inconsistent media ticket keypair")
            self.signer = signer

        keys = (public_key,) if previous_public_key is None else (public_key, previous_public_key)
        for key in keys:
            if type(key) is not bytes or len(key) != 32 or not crypto_core_ed25519_is_valid_point(key):
                raise ValueError("Invalid media ticket public key")
            if key == login_key:
                raise ValueError("Media ticket keys must differ from the controller JWT key")
        if len(set(keys)) != len(keys):
            raise ValueError("Duplicate media ticket public key")
        self.public_keys = keys

    def verify(self, ticket: str) -> dict | None:
        for key in self.public_keys:
            claims = verify_jwt(ticket, key, expected_audience=MEDIA_CONTENT_AUDIENCE)
            if claims is not None:
                return claims
        return None

# ── Network checks ────────────────────────────────────────────────────────

def is_wireguard_source(client_ip: str, config: AuthConfig) -> bool:
    """Check if a request originates from within a WireGuard bypass subnet."""
    try:
        addr = ipaddress.ip_address(client_ip)
        return any(addr in net for net in config._parsed_subnets())
    except ValueError:
        return False


# ── Scope checking ────────────────────────────────────────────────────────

def has_scope(ctx: AuthContext, required: str) -> bool:
    """Check if the auth context has the required scope. Admin implies all."""
    if SCOPE_ADMIN in ctx.scopes:
        return True
    return required in ctx.scopes


# ── First-run setup ──────────────────────────────────────────────────────

def setup_auth_password(env_password: str | None = None) -> tuple[str, str]:
    """
    Set up the admin password. Returns (password_hash, plaintext_password).

    If OZMA_AUTH_PASSWORD is set, uses that. Otherwise generates a random one.
    The plaintext is returned so main.py can print it on first run.
    """
    if env_password:
        return hash_password(env_password), env_password
    password = generate_admin_password()
    return hash_password(password), password
