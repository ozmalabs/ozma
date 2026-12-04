# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Phase 0 Controller Mobile API (`/api/v1/mobile/*`).

Implements mobile device enrollment, mTLS certificate lifecycle (Mobile Client CA),
WireGuard peer IP allocation in ``10.202.0.0/16``, Android Key Attestation / Play
Integrity verdict recording, per-user device limits, and immediate revocation per
``docs/security.md`` and ``docs/android-app-plan.md``.
"""

from __future__ import annotations

import base64
import binascii
import hashlib
import ipaddress
import json
import logging
import os
import secrets
import threading
import time
import uuid
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any, Callable, Mapping, Protocol, Sequence
from urllib.parse import parse_qs, unquote

from cryptography import x509
from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID
from fastapi import APIRouter, Body, HTTPException, Request, Response

try:  # controller modules are imported top-level in the app
    from auth import SCOPE_ADMIN, AuthContext
except ImportError:  # package-style import
    from .auth import SCOPE_ADMIN, AuthContext

log = logging.getLogger("ozma.mobile_enrollment")

MOBILE_WG_SUBNET = ipaddress.IPv4Network("10.202.0.0/16")
DEFAULT_TOKEN_TTL_SECONDS = 600  # 10 minutes
DEFAULT_CERT_LIFETIME_DAYS = 30
DEFAULT_MAX_DEVICES_PER_USER = 10
VALID_KEY_BACKING_TIERS = frozenset({"strongbox", "tee", "secure_enclave", "software"})
MAX_PHONE_AUDIO_FRAME_BYTES = 65536
MIN_PHONE_AUDIO_SAMPLE_RATE_HZ = 8000
MAX_PHONE_AUDIO_SAMPLE_RATE_HZ = 192000
VALID_PHONE_AUDIO_CHANNELS = frozenset({1, 2})
MAX_PHONE_VIDEO_FRAME_BYTES = 524288
MIN_PHONE_VIDEO_DIMENSION = 1
MAX_PHONE_VIDEO_DIMENSION = 4096
VALID_PHONE_VIDEO_CODECS = frozenset({"jpeg", "h264", "h265"})

# Mobile Client CA / device state persistence. The production controller passes
# an explicit state directory; unit tests may keep the manager in-memory by
# omitting state_dir.
DEFAULT_MOBILE_STATE_DIR = Path(__file__).resolve().parent / "mobile_state"
MOBILE_CA_CERT_FILE = "mobile-ca.cert.pem"
MOBILE_CA_KEY_FILE = "mobile-ca.key.pem"
MOBILE_STATE_FILE = "mobile-enrollment-state.json"
MOBILE_STATE_VERSION = 1

# Renewal proof-of-possession. The signed payload is newline-delimited and
# domain-separated; the signature is ECDSA P-256/SHA-256 made by the private key
# of the *current* client certificate.
RENEW_PROOF_DOMAIN = "ozma-mobile-renew-proof-v1"
MAX_RENEW_PROOF_AGE_SECONDS = 300
MAX_RENEW_PROOF_TTL_SECONDS = 600
RENEW_PROOF_FUTURE_SKEW_SECONDS = 60
MAX_RENEW_SIGNATURE_BYTES = 1024

TRUSTED_CLIENT_CERT_PROXY_ENV = "OZMA_TRUST_CLIENT_CERT_PROXY"
CLIENT_CERT_PROXY_HEADERS = ("x-client-cert", "x-ssl-client-cert")


class MobileEnrollmentError(Exception):
    """Typed domain error raised by ``MobileEnrollmentManager``."""

    def __init__(self, code: str, message: str, status_code: int = 400) -> None:
        super().__init__(message)
        self.code = code
        self.message = message
        self.status_code = status_code


def _http_error(err: MobileEnrollmentError) -> HTTPException:
    return HTTPException(
        status_code=err.status_code,
        detail={"code": err.code, "message": err.message},
    )


def _utc_now(now_fn: Callable[[], float] | None = None) -> datetime:
    ts = now_fn() if now_fn is not None else time.time()
    return datetime.fromtimestamp(ts, tz=timezone.utc)


def _validate_wg_public_key(key_b64: str) -> str:
    """Validate a WireGuard X25519 base64-encoded 32-byte public key."""
    cleaned = (key_b64 or "").strip()
    if not cleaned:
        raise MobileEnrollmentError("invalid_wg_key", "wg_public_key is required", 400)
    try:
        raw = base64.b64decode(cleaned, validate=True)
    except (binascii.Error, ValueError) as exc:
        raise MobileEnrollmentError("invalid_wg_key", f"invalid base64 wg_public_key: {exc}", 400) from exc
    if len(raw) != 32 or raw == b"\x00" * 32:
        raise MobileEnrollmentError(
            "invalid_wg_key",
            "wg_public_key must decode to a non-zero 32-byte X25519 key",
            400,
        )
    return cleaned


def _extract_p256_public_key(
    *,
    mtls_public_key_pem: str | None = None,
    csr_pem: str | None = None,
) -> ec.EllipticCurvePublicKey:
    """Parse and validate a P-256 public key from PEM public key or PKCS#10 CSR."""
    if csr_pem:
        try:
            csr = x509.load_pem_x509_csr(csr_pem.encode("utf-8"))
        except ValueError as exc:
            raise MobileEnrollmentError("invalid_csr", f"invalid CSR PEM: {exc}", 400) from exc
        if not csr.is_signature_valid:
            raise MobileEnrollmentError("invalid_csr", "CSR signature is invalid", 400)
        pub = csr.public_key()
    elif mtls_public_key_pem:
        try:
            pub = serialization.load_pem_public_key(mtls_public_key_pem.encode("utf-8"))
        except ValueError as exc:
            raise MobileEnrollmentError("invalid_mtls_key", f"invalid mTLS public key PEM: {exc}", 400) from exc
    else:
        raise MobileEnrollmentError(
            "invalid_mtls_key",
            "one of mtls_public_key_pem or csr_pem is required",
            400,
        )

    if not isinstance(pub, ec.EllipticCurvePublicKey) or not isinstance(pub.curve, ec.SECP256R1):
        raise MobileEnrollmentError(
            "invalid_mtls_key",
            "mTLS key must be an EC P-256 (secp256r1) key",
            400,
        )
    return pub


def _spki_der(public_key: ec.EllipticCurvePublicKey) -> bytes:
    """Canonical DER SubjectPublicKeyInfo for a P-256 public key."""
    return public_key.public_bytes(
        serialization.Encoding.DER,
        serialization.PublicFormat.SubjectPublicKeyInfo,
    )


def _spki_sha256(public_key: ec.EllipticCurvePublicKey) -> str:
    return hashlib.sha256(_spki_der(public_key)).hexdigest()


def build_renew_proof_payload(
    *,
    old_cert_fingerprint: str,
    new_spki_sha256: str,
    user_id: str,
    device_id: str,
    timestamp: int,
    expires_at: int,
) -> bytes:
    """Canonical, domain-separated payload signed during certificate renewal.

    Every field is bound into the signature so a proof cannot be transplanted
    to another certificate, device, key, or time window.
    """
    fields = (
        RENEW_PROOF_DOMAIN,
        f"old_cert_sha256={old_cert_fingerprint}",
        f"new_spki_sha256={new_spki_sha256}",
        f"user_id={user_id}",
        f"device_id={device_id}",
        f"timestamp={int(timestamp)}",
        f"expires_at={int(expires_at)}",
    )
    return ("\n".join(fields) + "\n").encode("utf-8")


def _decode_renew_signature(raw: Any) -> bytes:
    if isinstance(raw, bytes):
        signature = raw
    elif isinstance(raw, str):
        try:
            signature = base64.b64decode(raw.strip(), validate=True)
        except (binascii.Error, ValueError) as exc:
            raise MobileEnrollmentError(
                "invalid_renew_proof", "renewal signature is not valid base64", 401
            ) from exc
    else:
        raise MobileEnrollmentError(
            "renew_proof_required", "renewal proof signature is required", 401
        )
    if not signature or len(signature) > MAX_RENEW_SIGNATURE_BYTES:
        raise MobileEnrollmentError(
            "invalid_renew_proof", "renewal signature has an invalid length", 401
        )
    return signature


def _proof_timestamp(value: Any, field: str) -> int:
    if isinstance(value, bool) or not isinstance(value, (int, float, str)):
        raise MobileEnrollmentError(
            "invalid_renew_proof", f"renewal proof {field} is required", 401
        )
    try:
        parsed = int(value)
    except (TypeError, ValueError) as exc:
        raise MobileEnrollmentError(
            "invalid_renew_proof", f"renewal proof {field} must be an integer", 401
        ) from exc
    return parsed


def _ensure_private_dir(directory: Path) -> None:
    try:
        directory.mkdir(parents=True, exist_ok=True, mode=0o700)
        os.chmod(directory, 0o700)
    except OSError as exc:
        raise MobileEnrollmentError(
            "mobile_state_io", f"create mobile state directory {directory}: {exc}", 500
        ) from exc


def _secure_write(path: Path, data: bytes) -> None:
    """Atomically write a ``0600`` file inside an already-private directory."""
    tmp = path.with_name(f".{path.name}.tmp.{os.getpid()}.{threading.get_ident()}")
    try:
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        try:
            os.write(fd, data)
            os.fsync(fd)
        finally:
            os.close(fd)
        os.chmod(tmp, 0o600)
        os.replace(tmp, path)
        os.chmod(path, 0o600)
    except OSError as exc:
        try:
            tmp.unlink(missing_ok=True)
        except OSError:
            pass
        raise MobileEnrollmentError(
            "mobile_state_io", f"write mobile state file {path}: {exc}", 500
        ) from exc


def _parse_trusted_proxy_networks(raw: str | Sequence[str] | None) -> tuple[ipaddress._BaseNetwork, ...]:
    """Parse ``OZMA_TRUST_CLIENT_CERT_PROXY`` CIDRs."""
    if raw is None:
        return ()
    entries = [raw] if isinstance(raw, str) else list(raw)
    networks: list[ipaddress._BaseNetwork] = []
    for entry in entries:
        for part in str(entry or "").replace(";", ",").split(","):
            cleaned = part.strip()
            if not cleaned:
                continue
            try:
                networks.append(ipaddress.ip_network(cleaned, strict=False))
            except ValueError as exc:
                raise MobileEnrollmentError(
                    "invalid_client_cert_proxy",
                    f"invalid trusted client certificate proxy CIDR: {cleaned}",
                    500,
                ) from exc
    return tuple(networks)


def _client_ip(request: Request) -> ipaddress._BaseAddress | None:
    client = request.client
    if client is None or not client.host:
        return None
    try:
        address = ipaddress.ip_address(client.host)
    except ValueError:
        return None
    if isinstance(address, ipaddress.IPv6Address) and address.ipv4_mapped is not None:
        return address.ipv4_mapped
    return address


def _der_cert_to_pem(der: bytes) -> str:
    try:
        cert = x509.load_der_x509_certificate(der)
    except ValueError as exc:
        raise MobileEnrollmentError(
            "invalid_client_cert", f"invalid DER client certificate: {exc}", 401
        ) from exc
    return cert.public_bytes(serialization.Encoding.PEM).decode("ascii")


def _normalise_client_cert(value: Any) -> str:
    if isinstance(value, bytes):
        if b"BEGIN CERTIFICATE" in value:
            return value.decode("utf-8", errors="strict")
        return _der_cert_to_pem(value)
    if not isinstance(value, str) or not value.strip():
        return ""
    text = value.strip()
    if "BEGIN CERTIFICATE" in text:
        return text
    decoded = unquote(text)
    if "BEGIN CERTIFICATE" in decoded:
        return decoded
    try:
        return base64.b64decode(decoded, validate=True).decode("utf-8")
    except (binascii.Error, UnicodeDecodeError):
        return decoded


def _tls_peer_certificate(request: Request) -> str:
    """Read a peer certificate only from the ASGI/TLS transport, never headers."""
    extensions = request.scope.get("extensions")
    if isinstance(extensions, dict):
        tls = extensions.get("tls")
        if isinstance(tls, dict):
            for key in ("client_cert", "peer_cert"):
                cert = _normalise_client_cert(tls.get(key))
                if cert:
                    return cert
            chain = tls.get("client_cert_chain")
            if isinstance(chain, (list, tuple)) and chain:
                cert = _normalise_client_cert(chain[0])
                if cert:
                    return cert

    ssl_object = request.scope.get("ssl_object")
    if ssl_object is not None:
        getter = getattr(ssl_object, "getpeercert", None)
        if callable(getter):
            try:
                der = getter(binary_form=True)
            except TypeError:
                der = None
            except Exception:
                der = None
            if der:
                return _der_cert_to_pem(der)

    transport = request.scope.get("transport")
    if transport is not None:
        getter = getattr(transport, "get_extra_info", None)
        if callable(getter):
            try:
                peercert = getter("peercert")
            except Exception:
                peercert = None
            if peercert:
                return _normalise_client_cert(peercert)

    state_cert = getattr(request.state, "mtls_cert_pem", None)
    if state_cert:
        return _normalise_client_cert(state_cert)
    return ""


class AttestationVerifier(Protocol):
    """Server-side attestation verifier plug-in.

    Implementations must validate a Play Integrity token, an Android Key
    Attestation chain, or an iOS App Attest assertion against the platform's
    trust roots. Only an exact ``True`` return means the token is verified;
    ``False`` or an exception is a failure. The controller never treats
    client-supplied ``verified`` flags or verdict JSON as evidence.
    """

    def verify(
        self,
        *,
        token: str,
        platform: str,
        key_backing_tier: str,
        user_id: str,
        device_id: str,
    ) -> bool:
        """Return ``True`` only when the attestation token verifies."""


def _evaluate_attestation(
    *,
    platform: str,
    key_backing_tier: str,
    attestation_token: str | None,
    verifier: AttestationVerifier | None,
    user_id: str,
    device_id: str,
) -> tuple[str, list[str]]:
    """Evaluate server-side attestation without trusting client assertions.

    Returns ``(verdict, reasons)`` where ``verdict`` is one of ``"verified"``,
    ``"unverified"``, or ``"failed"``. Without a configured verifier every
    enrollment is ``unverified``; a policy that requires integrity must then
    fail closed (the caller enforces that).
    """
    reasons: list[str] = []
    tier = (key_backing_tier or "software").strip().lower()
    if tier not in VALID_KEY_BACKING_TIERS:
        raise MobileEnrollmentError(
            "invalid_key_backing_tier",
            f"unsupported key_backing_tier: {key_backing_tier}",
            400,
        )

    token = (attestation_token or "").strip()
    if not token:
        reasons.append("missing_attestation_token")
        return "unverified", reasons

    if verifier is None:
        reasons.append("attestation_verifier_not_configured")
        return "unverified", reasons

    try:
        accepted = verifier.verify(
            token=token,
            platform=platform,
            key_backing_tier=tier,
            user_id=user_id,
            device_id=device_id,
        )
    except Exception:  # verifier failures are policy failures, not 500s
        log.warning(
            "Attestation verifier %s raised for platform=%s device=%s",
            type(verifier).__name__,
            platform,
            device_id,
            exc_info=True,
        )
        return "failed", ["attestation_verification_error"]

    if accepted is not True:
        return "failed", ["attestation_verification_failed"]

    return "verified", reasons


def _parse_node_enroll_uri(uri: str) -> dict[str, str | None]:
    """Parse an ``ozma-node-enroll://v1/<token>[/<target>[/<endpoint>]][?...]`` URI."""
    cleaned = (uri or "").strip()
    prefix = "ozma-node-enroll://"
    if not cleaned.lower().startswith(prefix):
        raise MobileEnrollmentError(
            "invalid_payload",
            "node onboarding URI must start with ozma-node-enroll://",
            400,
        )
    rest = cleaned[len(prefix):]
    path_part, _, query_part = rest.partition("?")
    segments = [unquote(seg) for seg in path_part.split("/") if seg]
    if len(segments) < 2:
        raise MobileEnrollmentError(
            "invalid_payload",
            "ozma-node-enroll URI must include version and token",
            400,
        )
    version, token = segments[0], segments[1]
    if version != "v1":
        raise MobileEnrollmentError(
            "invalid_payload",
            f"unsupported node onboarding version: {version}",
            400,
        )
    if not token:
        raise MobileEnrollmentError("invalid_token", "onboarding token is required", 400)

    qs = parse_qs(query_part, keep_blank_values=False)

    def _q(key: str) -> str | None:
        vals = qs.get(key)
        if not vals:
            return None
        val = vals[0].strip()
        return val or None

    machine_class = (
        _q("machine_class")
        or _q("target")
        or _q("hardware_target")
        or (segments[2].strip() if len(segments) > 2 and segments[2].strip() else None)
    )
    endpoint = _q("endpoint") or (segments[3].strip() if len(segments) > 3 and segments[3].strip() else None)
    node_id = _q("node_id") or _q("name")

    return {
        "token": token,
        "machine_class": machine_class,
        "endpoint": endpoint,
        "node_id": node_id,
    }


@dataclass
class EnrollmentToken:
    token: str
    user_id: str
    created_at: float
    expires_at: float
    consumed: bool = False
    consumed_at: float | None = None
    device_id: str | None = None


@dataclass
class MobileDevice:
    device_id: str
    user_id: str
    device_name: str
    platform: str
    wg_public_key: str
    assigned_ip: str
    mtls_public_key_pem: str
    cert_serial: str
    enrolled_at: float
    last_seen: float
    expires_at: float
    attestation_verdict: str
    attestation_reasons: list[str]
    key_backing_tier: str
    play_integrity_verdict: Any = None
    revoked: bool = False
    revoked_at: float | None = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "device_id": self.device_id,
            "user_id": self.user_id,
            "device_name": self.device_name,
            "platform": self.platform,
            "wg_public_key": self.wg_public_key,
            "assigned_ip": self.assigned_ip,
            "cert_serial": self.cert_serial,
            "enrolled_at": self.enrolled_at,
            "last_seen": self.last_seen,
            "expires_at": self.expires_at,
            "attestation_verdict": self.attestation_verdict,
            "attestation_reasons": list(self.attestation_reasons),
            "key_backing_tier": self.key_backing_tier,
            "revoked": self.revoked,
            "revoked_at": self.revoked_at,
        }


@dataclass
class OnboardedNode:
    node_id: str
    user_id: str
    machine_class: str
    endpoint: str | None
    assigned_ip: str
    onboarded_at: float
    payload: str | None = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "node_id": self.node_id,
            "user_id": self.user_id,
            "machine_class": self.machine_class,
            "endpoint": self.endpoint,
            "assigned_ip": self.assigned_ip,
            "onboarded_at": self.onboarded_at,
        }


@dataclass
class PhoneNode:
    device_id: str
    mesh_ip: str
    capabilities: dict[str, Any]
    ports: list[dict[str, Any]]
    connection: str
    vendor: str
    registered_at: float
    updated_at: float
    frames_received: int = 0
    bytes_received: int = 0
    last_seq: int | None = None
    last_audio_at: float | None = None
    video_frames_received: int = 0
    video_bytes_received: int = 0
    last_video_seq: int | None = None
    last_video_at: float | None = None
    last_video_width: int | None = None
    last_video_height: int | None = None
    last_video_codec: str | None = None
    last_video_frame: bytes | None = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "node_id": self.device_id,
            "device_id": self.device_id,
            "mesh_ip": self.mesh_ip,
            "capabilities": dict(self.capabilities),
            "ports": list(self.ports),
            "connection": self.connection,
            "vendor": self.vendor,
            "registered_at": self.registered_at,
            "updated_at": self.updated_at,
            "frames_received": self.frames_received,
            "bytes_received": self.bytes_received,
            "last_seq": self.last_seq,
            "last_audio_at": self.last_audio_at,
            "video_frames_received": self.video_frames_received,
            "video_bytes_received": self.video_bytes_received,
            "last_video_seq": self.last_video_seq,
            "last_video_at": self.last_video_at,
            "last_video_width": self.last_video_width,
            "last_video_height": self.last_video_height,
            "last_video_codec": self.last_video_codec,
        }


VALID_APPROVAL_DECISIONS = frozenset({"approve", "deny", "always_allow", "always-allow"})
_DECISION_TO_STATUS = {
    "approve": ("approve", "approved"),
    "deny": ("deny", "denied"),
    "always_allow": ("always_allow", "always_allowed"),
    "always-allow": ("always_allow", "always_allowed"),
}


@dataclass
class AgentApproval:
    """Pending or decided agent action approval item."""

    id: str
    agent_name: str
    action_summary: str
    workstation: str
    created_at: str
    action_type: str = ""
    status: str = "pending"
    decision: str | None = None
    decided_by: str | None = None
    decided_at: str | None = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "agent_name": self.agent_name,
            "action_summary": self.action_summary,
            "workstation": self.workstation,
            "node_name": self.workstation,
            "created_at": self.created_at,
            "action_type": self.action_type,
            "status": self.status,
            "decision": self.decision,
            "decided_by": self.decided_by,
            "decided_at": self.decided_at,
        }


class AgentApprovalQueue:
    """Thread-safe queue for controller agent approvals and pause/resume state."""

    def __init__(self, *, now_fn: Callable[[], float] | None = None) -> None:
        self._lock = threading.Lock()
        self._now_fn = now_fn or time.time
        self._approvals: dict[str, AgentApproval] = {}
        self._always_allowed_rules: set[str] = set()
        self._paused = False
        self._paused_at: str | None = None
        self._updated_by: str | None = None

    def enqueue(
        self,
        action_summary: str,
        *,
        agent_name: str = "ozma-agent",
        workstation: str = "",
        approval_id: str | None = None,
        action_type: str = "",
    ) -> AgentApproval:
        cleaned_summary = (action_summary or "").strip()
        if not cleaned_summary:
            raise MobileEnrollmentError("invalid_approval", "action_summary is required", 400)
        resolved_id = (approval_id or "").strip() or f"apr_{secrets.token_hex(8)}"
        resolved_agent = (agent_name or "ozma-agent").strip() or "ozma-agent"
        resolved_workstation = (workstation or "").strip()
        resolved_type = (action_type or "").strip()
        created_at = _utc_now(self._now_fn).isoformat()

        with self._lock:
            if resolved_id in self._approvals:
                raise MobileEnrollmentError(
                    "approval_already_exists",
                    f"Approval {resolved_id} already exists",
                    409,
                )
            item = AgentApproval(
                id=resolved_id,
                agent_name=resolved_agent,
                action_summary=cleaned_summary,
                workstation=resolved_workstation,
                created_at=created_at,
                action_type=resolved_type,
            )
            self._approvals[resolved_id] = item
            return item

    def list_pending(self) -> list[dict[str, Any]]:
        with self._lock:
            return [item.to_dict() for item in self._approvals.values() if item.status == "pending"]

    def get(self, approval_id: str) -> AgentApproval:
        cleaned_id = (approval_id or "").strip()
        with self._lock:
            item = self._approvals.get(cleaned_id)
            if item is None:
                raise MobileEnrollmentError("approval_not_found", f"Approval {cleaned_id} not found", 404)
            return item

    def decide(
        self,
        approval_id: str,
        decision: str,
        *,
        decided_by: str | None = None,
    ) -> dict[str, Any]:
        norm = (decision or "").strip().lower()
        if norm not in _DECISION_TO_STATUS:
            raise MobileEnrollmentError(
                "invalid_decision",
                f"Unsupported decision: {decision}",
                400,
            )
        canonical_decision, target_status = _DECISION_TO_STATUS[norm]
        cleaned_id = (approval_id or "").strip()
        decided_at = _utc_now(self._now_fn).isoformat()

        with self._lock:
            item = self._approvals.get(cleaned_id)
            if item is None:
                raise MobileEnrollmentError("approval_not_found", f"Approval {cleaned_id} not found", 404)
            if item.status != "pending":
                raise MobileEnrollmentError(
                    "approval_already_decided",
                    f"Approval {cleaned_id} has already been decided ({item.status})",
                    409,
                )
            item.status = target_status
            item.decision = canonical_decision
            item.decided_by = decided_by
            item.decided_at = decided_at
            if canonical_decision == "always_allow":
                rule_key = item.action_type or item.action_summary
                self._always_allowed_rules.add(rule_key)
            snapshot = item.to_dict()

        return {
            "ok": True,
            "approval": snapshot,
            "decision": canonical_decision,
            "status": target_status,
        }

    def set_paused(self, paused: bool, *, actor: str | None = None) -> dict[str, Any]:
        with self._lock:
            self._paused = bool(paused)
            self._paused_at = _utc_now(self._now_fn).isoformat() if self._paused else None
            self._updated_by = actor
            return self._status_locked()

    def status(self) -> dict[str, Any]:
        with self._lock:
            return self._status_locked()

    def _status_locked(self) -> dict[str, Any]:
        pending_count = sum(1 for item in self._approvals.values() if item.status == "pending")
        return {
            "ok": True,
            "paused": self._paused,
            "state": "paused" if self._paused else "running",
            "pending_count": pending_count,
            "always_allowed_rules": sorted(self._always_allowed_rules),
            "paused_at": self._paused_at,
            "updated_by": self._updated_by,
        }


class MobileClientCA:
    """Dedicated P-256 Mobile Client CA for signing mobile mTLS certificates.

    With ``state_dir`` the CA certificate/key pair is persisted as
    ``mobile-ca.cert.pem``/``mobile-ca.key.pem`` (``0600`` inside ``0700``) and
    loaded on the next start. A missing pair is created once; a partial,
    malformed, or mismatched pair raises a typed error instead of silently
    regenerating and invalidating every enrolled device.
    """

    def __init__(
        self,
        common_name: str = "Ozma Mobile Client CA",
        *,
        state_dir: str | os.PathLike[str] | None = None,
    ) -> None:
        self._common_name = common_name
        self._state_dir = Path(state_dir).expanduser() if state_dir is not None else None
        if self._state_dir is None:
            self._generate()
        else:
            _ensure_private_dir(self._state_dir)
            cert_path = self._state_dir / MOBILE_CA_CERT_FILE
            key_path = self._state_dir / MOBILE_CA_KEY_FILE
            cert_present = cert_path.is_file()
            key_present = key_path.is_file()
            if cert_present != key_present:
                raise MobileEnrollmentError(
                    "mobile_ca_incomplete",
                    f"mobile CA state must contain both {MOBILE_CA_CERT_FILE} and {MOBILE_CA_KEY_FILE}",
                    500,
                )
            if cert_present and key_present:
                self._load(cert_path, key_path)
            else:
                self._generate()
                self._persist()

    def _generate(self) -> None:
        self._private_key = ec.generate_private_key(ec.SECP256R1())
        now = datetime.now(timezone.utc)
        subject = issuer = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, self._common_name)])
        self._ca_cert = (
            x509.CertificateBuilder()
            .subject_name(subject)
            .issuer_name(issuer)
            .public_key(self._private_key.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(now - timedelta(minutes=5))
            .not_valid_after(now + timedelta(days=3650))
            .add_extension(x509.BasicConstraints(ca=True, path_length=0), critical=True)
            .add_extension(
                x509.KeyUsage(
                    digital_signature=False,
                    content_commitment=False,
                    key_encipherment=False,
                    data_encipherment=False,
                    key_agreement=False,
                    key_cert_sign=True,
                    crl_sign=True,
                    encipher_only=False,
                    decipher_only=False,
                ),
                critical=True,
            )
            .sign(self._private_key, hashes.SHA256())
        )
        self.ca_cert_pem = self._ca_cert.public_bytes(serialization.Encoding.PEM).decode("ascii")
        self.fingerprint = self._ca_cert.fingerprint(hashes.SHA256()).hex()

    def _persist(self) -> None:
        assert self._state_dir is not None
        _ensure_private_dir(self._state_dir)
        key_pem = self._private_key.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        )
        _secure_write(self._state_dir / MOBILE_CA_KEY_FILE, key_pem)
        _secure_write(
            self._state_dir / MOBILE_CA_CERT_FILE,
            self.ca_cert_pem.encode("ascii"),
        )
        try:
            os.chmod(self._state_dir / MOBILE_CA_KEY_FILE, 0o600)
            os.chmod(self._state_dir / MOBILE_CA_CERT_FILE, 0o600)
        except OSError as exc:
            raise MobileEnrollmentError(
                "mobile_state_io", f"restrict mobile CA permissions: {exc}", 500
            ) from exc

    def _load(self, cert_path: Path, key_path: Path) -> None:
        try:
            cert_bytes = cert_path.read_bytes()
            key_bytes = key_path.read_bytes()
        except OSError as exc:
            raise MobileEnrollmentError(
                "mobile_ca_io", f"read mobile CA state {self._state_dir}: {exc}", 500
            ) from exc
        try:
            cert = x509.load_pem_x509_certificate(cert_bytes)
            key = serialization.load_pem_private_key(key_bytes, password=None)
        except (ValueError, TypeError) as exc:
            raise MobileEnrollmentError(
                "mobile_ca_corrupt", f"mobile CA state is malformed: {exc}", 500
            ) from exc
        if not isinstance(key, ec.EllipticCurvePrivateKey) or not isinstance(key.curve, ec.SECP256R1):
            raise MobileEnrollmentError(
                "mobile_ca_corrupt", "mobile CA key must be an EC P-256 private key", 500
            )
        cert_public = cert.public_key()
        if not isinstance(cert_public, ec.EllipticCurvePublicKey) or _spki_der(cert_public) != _spki_der(key.public_key()):
            raise MobileEnrollmentError(
                "mobile_ca_corrupt", "mobile CA certificate does not match its private key", 500
            )
        try:
            constraints = cert.extensions.get_extension_for_class(x509.BasicConstraints).value
        except x509.ExtensionNotFound as exc:
            raise MobileEnrollmentError(
                "mobile_ca_corrupt", "mobile CA certificate has no basic constraints", 500
            ) from exc
        if not constraints.ca:
            raise MobileEnrollmentError(
                "mobile_ca_corrupt", "mobile CA certificate is not a CA certificate", 500
            )
        try:
            os.chmod(key_path, 0o600)
            os.chmod(cert_path, 0o600)
            os.chmod(cert_path.parent, 0o700)
        except OSError as exc:
            raise MobileEnrollmentError(
                "mobile_state_io", f"restrict mobile CA permissions: {exc}", 500
            ) from exc
        self._ca_cert = cert
        self._private_key = key
        self.ca_cert_pem = cert.public_bytes(serialization.Encoding.PEM).decode("ascii")
        self.fingerprint = cert.fingerprint(hashes.SHA256()).hex()

    @property
    def ca_cert(self) -> x509.Certificate:
        return self._ca_cert

    def issue_client_cert(
        self,
        *,
        user_id: str,
        device_id: str,
        public_key: ec.EllipticCurvePublicKey,
        lifetime_days: int = DEFAULT_CERT_LIFETIME_DAYS,
        now: datetime | None = None,
    ) -> tuple[str, str, datetime]:
        """Issue a P-256 mTLS client certificate with ``CN=<user_id>:<device_id>``."""
        issued_at = now or datetime.now(timezone.utc)
        expires_at = issued_at + timedelta(days=lifetime_days)
        cn = f"{user_id}:{device_id}"
        serial = x509.random_serial_number()
        cert = (
            x509.CertificateBuilder()
            .subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, cn)]))
            .issuer_name(self._ca_cert.subject)
            .public_key(public_key)
            .serial_number(serial)
            .not_valid_before(issued_at - timedelta(minutes=1))
            .not_valid_after(expires_at)
            .add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
            .add_extension(
                x509.KeyUsage(
                    digital_signature=True,
                    content_commitment=False,
                    key_encipherment=False,
                    data_encipherment=False,
                    key_agreement=False,
                    key_cert_sign=False,
                    crl_sign=False,
                    encipher_only=False,
                    decipher_only=False,
                ),
                critical=True,
            )
            .add_extension(
                x509.ExtendedKeyUsage([ExtendedKeyUsageOID.CLIENT_AUTH]),
                critical=False,
            )
            .sign(self._private_key, hashes.SHA256())
        )
        cert_pem = cert.public_bytes(serialization.Encoding.PEM).decode("ascii")
        return cert_pem, format(serial, "x"), expires_at

    def verify_client_cert(
        self,
        cert_pem: str,
        *,
        now: datetime | None = None,
    ) -> tuple[x509.Certificate, str, str, str]:
        """Verify cert signature against Mobile Client CA and validity window.

        Returns ``(cert, user_id, device_id, serial_hex)``.
        """
        try:
            cert = x509.load_pem_x509_certificate(cert_pem.encode("utf-8"))
        except ValueError as exc:
            raise MobileEnrollmentError("invalid_client_cert", f"invalid mTLS certificate: {exc}", 401) from exc

        try:
            self._ca_cert.public_key().verify(
                cert.signature,
                cert.tbs_certificate_bytes,
                ec.ECDSA(cert.signature_hash_algorithm),
            )
        except Exception as exc:
            raise MobileEnrollmentError("invalid_client_cert", "mTLS certificate signature invalid", 401) from exc

        check_now = now or datetime.now(timezone.utc)
        if check_now < cert.not_valid_before_utc or check_now > cert.not_valid_after_utc:
            raise MobileEnrollmentError("cert_expired", "mTLS certificate is expired or not yet valid", 401)

        cn_attrs = cert.subject.get_attributes_for_oid(NameOID.COMMON_NAME)
        if not cn_attrs or ":" not in cn_attrs[0].value:
            raise MobileEnrollmentError("invalid_client_cert", "mTLS certificate CN must be <user_id>:<device_id>", 401)
        user_id, device_id = cn_attrs[0].value.split(":", 1)
        return cert, user_id, device_id, format(cert.serial_number, "x")


class MobileEnrollmentManager:
    """Manages mobile QR enrollment tokens, IPAM, devices, mTLS certs, and revocation."""

    def __init__(
        self,
        *,
        controller_endpoint: str = "https://controller.ozma.local:8443",
        wg_endpoint: str = "controller.ozma.local:51820",
        wg_controller_public_key: str = "",
        wg_allowed_ips: list[str] | None = None,
        token_ttl_seconds: int = DEFAULT_TOKEN_TTL_SECONDS,
        cert_lifetime_days: int = DEFAULT_CERT_LIFETIME_DAYS,
        max_devices_per_user: int = DEFAULT_MAX_DEVICES_PER_USER,
        require_device_integrity: bool = False,
        mobile_ca: MobileClientCA | None = None,
        state_dir: str | os.PathLike[str] | None = None,
        attestation_verifier: AttestationVerifier | None = None,
        trusted_client_cert_proxies: str | Sequence[str] | None = None,
        now_fn: Callable[[], float] | None = None,
        on_add_wg_peer: Callable[[MobileDevice], None] | None = None,
        on_remove_wg_peer: Callable[[MobileDevice], None] | None = None,
        on_drop_sessions: Callable[[str], None] | None = None,
    ) -> None:
        self._lock = threading.Lock()
        self._state_dir = Path(state_dir).expanduser() if state_dir is not None else None
        if self._state_dir is not None:
            _ensure_private_dir(self._state_dir)
        self._ca = mobile_ca or MobileClientCA(state_dir=self._state_dir)
        self._controller_endpoint = controller_endpoint
        self._wg_endpoint = wg_endpoint
        self._wg_controller_public_key = wg_controller_public_key or base64.b64encode(b"ozma-ctrl-wg-key-000000000000000").decode("ascii")
        self._wg_allowed_ips = wg_allowed_ips or ["10.200.0.0/16", "10.201.0.0/16", "10.202.0.0/16", "10.203.0.0/16"]
        self._token_ttl_seconds = token_ttl_seconds
        self._cert_lifetime_days = cert_lifetime_days
        self.max_devices_per_user = max_devices_per_user
        self.require_device_integrity = require_device_integrity
        self._attestation_verifier = attestation_verifier
        if trusted_client_cert_proxies is None:
            trusted_client_cert_proxies = os.environ.get(TRUSTED_CLIENT_CERT_PROXY_ENV, "")
        self._trusted_client_cert_proxies = _parse_trusted_proxy_networks(
            trusted_client_cert_proxies
        )
        self._now_fn = now_fn or time.time
        self._on_add_wg_peer = on_add_wg_peer
        self._on_remove_wg_peer = on_remove_wg_peer
        self._on_drop_sessions = on_drop_sessions

        self._tokens: dict[str, EnrollmentToken] = {}
        self._devices: dict[str, MobileDevice] = {}
        self._onboarded_nodes: dict[str, OnboardedNode] = {}
        self._phone_nodes: dict[str, PhoneNode] = {}
        self._wg_peers: dict[str, dict[str, str]] = {}
        self._active_sessions: dict[str, set[str]] = {}
        self._revoked_serials: set[str] = set()
        self._used_renew_proofs: set[str] = set()
        self._next_ip_offset = 2  # skip .0.0 (network) and .0.1 (controller gateway)
        self._agent_queue = AgentApprovalQueue(now_fn=self._now_fn)
        self._display_ir_actions: list[dict[str, Any]] = []
        self._doorbell_states: dict[str, dict[str, Any]] = {}
        self._phone_audio_downlink: dict[str, dict[str, Any]] = {}
        self._phone_video_downlink: dict[str, dict[str, Any]] = {}
        if self._state_dir is not None:
            self._load_state()

    @property
    def state_dir(self) -> Path | None:
        return self._state_dir

    @property
    def attestation_verifier(self) -> AttestationVerifier | None:
        return self._attestation_verifier

    @property
    def trusted_client_cert_proxies(self) -> tuple[ipaddress._BaseNetwork, ...]:
        return self._trusted_client_cert_proxies

    def _state_path(self) -> Path:
        assert self._state_dir is not None
        return self._state_dir / MOBILE_STATE_FILE

    def _load_state(self) -> None:
        path = self._state_path()
        if not path.exists():
            return
        try:
            raw = json.loads(path.read_text(encoding="utf-8"))
        except OSError as exc:
            raise MobileEnrollmentError(
                "mobile_state_io", f"read mobile state {path}: {exc}", 500
            ) from exc
        except ValueError as exc:
            raise MobileEnrollmentError(
                "mobile_state_corrupt", f"mobile state {path} is not valid JSON: {exc}", 500
            ) from exc
        if not isinstance(raw, dict) or raw.get("version") != MOBILE_STATE_VERSION:
            raise MobileEnrollmentError(
                "mobile_state_corrupt", f"mobile state {path} has an unsupported schema", 500
            )
        if raw.get("ca_fingerprint") != self._ca.fingerprint:
            raise MobileEnrollmentError(
                "mobile_state_corrupt",
                "mobile state belongs to a different Mobile Client CA",
                500,
            )
        try:
            revoked = raw.get("revoked_serials", [])
            proofs = raw.get("used_renew_proofs", [])
            next_offset = raw.get("next_ip_offset", 2)
            devices = raw.get("devices", [])
            if not isinstance(revoked, list) or not all(isinstance(s, str) for s in revoked):
                raise ValueError("revoked_serials must be a string list")
            if not isinstance(proofs, list) or not all(isinstance(s, str) for s in proofs):
                raise ValueError("used_renew_proofs must be a string list")
            if isinstance(next_offset, bool) or not isinstance(next_offset, int) or next_offset < 2:
                raise ValueError("next_ip_offset must be an integer >= 2")
            if not isinstance(devices, list):
                raise ValueError("devices must be a list")
            loaded_devices = [self._device_from_state(item) for item in devices]
        except (TypeError, ValueError, KeyError) as exc:
            raise MobileEnrollmentError(
                "mobile_state_corrupt", f"mobile state {path} is malformed: {exc}", 500
            ) from exc

        self._devices = {device.device_id: device for device in loaded_devices}
        self._revoked_serials = set(revoked)
        self._used_renew_proofs = set(proofs)
        self._next_ip_offset = next_offset
        self._wg_peers = {
            device.device_id: {
                "public_key": device.wg_public_key,
                "allowed_ips": f"{device.assigned_ip}/32",
            }
            for device in loaded_devices
            if not device.revoked and device.cert_serial not in self._revoked_serials
        }

    @staticmethod
    def _device_from_state(raw: Any) -> MobileDevice:
        if not isinstance(raw, dict):
            raise ValueError("device entry must be an object")
        required = (
            "device_id",
            "user_id",
            "device_name",
            "platform",
            "wg_public_key",
            "assigned_ip",
            "mtls_public_key_pem",
            "cert_serial",
            "enrolled_at",
            "last_seen",
            "expires_at",
            "attestation_verdict",
            "key_backing_tier",
        )
        missing = [key for key in required if key not in raw]
        if missing:
            raise ValueError(f"device entry missing {', '.join(missing)}")
        reasons = raw.get("attestation_reasons", [])
        if not isinstance(reasons, list) or not all(isinstance(item, str) for item in reasons):
            raise ValueError("attestation_reasons must be a string list")
        revoked = raw.get("revoked", False)
        if not isinstance(revoked, bool):
            raise ValueError("revoked must be a boolean")
        revoked_at = raw.get("revoked_at")
        if revoked_at is not None and not isinstance(revoked_at, (int, float)):
            raise ValueError("revoked_at must be a number or null")
        return MobileDevice(
            device_id=str(raw["device_id"]),
            user_id=str(raw["user_id"]),
            device_name=str(raw["device_name"]),
            platform=str(raw["platform"]),
            wg_public_key=str(raw["wg_public_key"]),
            assigned_ip=str(raw["assigned_ip"]),
            mtls_public_key_pem=str(raw["mtls_public_key_pem"]),
            cert_serial=str(raw["cert_serial"]),
            enrolled_at=float(raw["enrolled_at"]),
            last_seen=float(raw["last_seen"]),
            expires_at=float(raw["expires_at"]),
            attestation_verdict=str(raw["attestation_verdict"]),
            attestation_reasons=list(reasons),
            key_backing_tier=str(raw["key_backing_tier"]),
            play_integrity_verdict=None,
            revoked=revoked,
            revoked_at=float(revoked_at) if revoked_at is not None else None,
        )

    def _persist_state_locked(self) -> None:
        if self._state_dir is None:
            return
        payload = {
            "version": MOBILE_STATE_VERSION,
            "ca_fingerprint": self._ca.fingerprint,
            "next_ip_offset": self._next_ip_offset,
            "revoked_serials": sorted(self._revoked_serials),
            "used_renew_proofs": sorted(self._used_renew_proofs),
            "devices": [
                {
                    "device_id": device.device_id,
                    "user_id": device.user_id,
                    "device_name": device.device_name,
                    "platform": device.platform,
                    "wg_public_key": device.wg_public_key,
                    "assigned_ip": device.assigned_ip,
                    "mtls_public_key_pem": device.mtls_public_key_pem,
                    "cert_serial": device.cert_serial,
                    "enrolled_at": device.enrolled_at,
                    "last_seen": device.last_seen,
                    "expires_at": device.expires_at,
                    "attestation_verdict": device.attestation_verdict,
                    "attestation_reasons": list(device.attestation_reasons),
                    "key_backing_tier": device.key_backing_tier,
                    "revoked": device.revoked,
                    "revoked_at": device.revoked_at,
                }
                for device in self._devices.values()
            ],
        }
        try:
            encoded = json.dumps(payload, separators=(",", ":"), sort_keys=True).encode("utf-8")
        except (TypeError, ValueError) as exc:
            raise MobileEnrollmentError(
                "mobile_state_io", f"serialize mobile state: {exc}", 500
            ) from exc
        _secure_write(self._state_path(), encoded)


    @property
    def agent_queue(self) -> AgentApprovalQueue:
        return self._agent_queue

    @property
    def ca(self) -> MobileClientCA:
        return self._ca

    @property
    def revoked_serials(self) -> frozenset[str]:
        with self._lock:
            return frozenset(self._revoked_serials)

    @property
    def wg_peers(self) -> dict[str, dict[str, str]]:
        with self._lock:
            return dict(self._wg_peers)

    @property
    def onboarded_nodes(self) -> dict[str, OnboardedNode]:
        with self._lock:
            return dict(self._onboarded_nodes)

    @property
    def phone_nodes(self) -> dict[str, PhoneNode]:
        with self._lock:
            return dict(self._phone_nodes)

    def register_session(self, device_id: str, session_id: str) -> None:
        """Track an active relay session for a device (dropped on revocation)."""
        with self._lock:
            self._active_sessions.setdefault(device_id, set()).add(session_id)

    def active_sessions_for(self, device_id: str) -> set[str]:
        with self._lock:
            return set(self._active_sessions.get(device_id, set()))

    def create_enrollment_token(
        self,
        *,
        user_id: str,
        endpoint: str | None = None,
        ttl_seconds: int | None = None,
    ) -> dict[str, Any]:
        """Generate a single-use 160-bit QR enrollment token with 10-minute TTL."""
        uid = (user_id or "").strip()
        if not uid:
            raise MobileEnrollmentError("invalid_user", "user_id is required", 400)

        # 20 bytes = 160 bits of entropy
        token = secrets.token_urlsafe(20)
        now = self._now_fn()
        ttl = ttl_seconds if ttl_seconds is not None else self._token_ttl_seconds
        expires_at = now + ttl
        ep = (endpoint or self._controller_endpoint).strip()
        qr_uri = f"ozma-enroll://v1/{token}/{self._ca.fingerprint}/{ep}"

        record = EnrollmentToken(
            token=token,
            user_id=uid,
            created_at=now,
            expires_at=expires_at,
        )
        with self._lock:
            self._tokens[token] = record

        return {
            "token": token,
            "user_id": uid,
            "qr_uri": qr_uri,
            "controller_fingerprint": self._ca.fingerprint,
            "endpoint": ep,
            "created_at": now,
            "expires_at": expires_at,
        }

    def _consume_token_locked(self, token: str, now: float) -> EnrollmentToken:
        cleaned = (token or "").strip()
        record = self._tokens.get(cleaned)
        if record is None:
            raise MobileEnrollmentError("invalid_token", "enrollment token is invalid", 401)
        if record.consumed:
            raise MobileEnrollmentError("token_already_used", "enrollment token has already been used", 401)
        if now > record.expires_at:
            raise MobileEnrollmentError("token_expired", "enrollment token has expired", 401)
        record.consumed = True
        record.consumed_at = now
        return record

    def _allocate_ip_locked(self) -> str:
        """Allocate next free host IP in 10.202.0.0/16 (excluding network/gateway/broadcast)."""
        used = {d.assigned_ip for d in self._devices.values() if not d.revoked}
        used.update(n.assigned_ip for n in self._onboarded_nodes.values())
        base = int(MOBILE_WG_SUBNET.network_address)
        max_host = MOBILE_WG_SUBNET.num_addresses - 1  # exclude broadcast (.255.255)
        for _ in range(max_host - 2):
            if self._next_ip_offset >= max_host:
                self._next_ip_offset = 2
            candidate = str(ipaddress.IPv4Address(base + self._next_ip_offset))
            self._next_ip_offset += 1
            if candidate not in used:
                return candidate
        raise MobileEnrollmentError("ip_pool_exhausted", "no available IPs in 10.202.0.0/16", 503)

    def enroll(
        self,
        *,
        token: str,
        wg_public_key: str,
        mtls_public_key_pem: str | None = None,
        csr_pem: str | None = None,
        device_id: str | None = None,
        device_name: str = "",
        platform: str = "android",
        key_backing_tier: str = "software",
        attestation_token: str | None = None,
        key_attestation: Any = None,
        play_integrity_verdict: Any = None,
    ) -> dict[str, Any]:
        """Consume QR token and enroll a mobile device with WG peer + 30-day mTLS cert.

        ``key_attestation`` and ``play_integrity_verdict`` are accepted for wire
        compatibility but never trusted; only ``attestation_token`` passed to a
        configured :class:`AttestationVerifier` can produce a ``verified``
        verdict.
        """
        now = self._now_fn()
        wg_key = _validate_wg_public_key(wg_public_key)
        pub_key = _extract_p256_public_key(
            mtls_public_key_pem=mtls_public_key_pem,
            csr_pem=csr_pem,
        )

        with self._lock:
            tok_rec = self._consume_token_locked(token, now)

            dev_id = (device_id or "").strip() or str(uuid.uuid4())
            verdict, reasons = _evaluate_attestation(
                platform=(platform or "android").strip().lower(),
                key_backing_tier=key_backing_tier,
                attestation_token=attestation_token,
                verifier=self._attestation_verifier,
                user_id=tok_rec.user_id,
                device_id=dev_id,
            )

            if self.require_device_integrity and verdict != "verified":
                log.warning(
                    "Mobile enrollment rejected by require_device_integrity for user=%s verdict=%s reasons=%s",
                    tok_rec.user_id,
                    verdict,
                    reasons,
                )
                raise MobileEnrollmentError(
                    "integrity_required",
                    f"device integrity policy requires verified attestation (got {verdict})",
                    403,
                )

            if verdict != "verified":
                log.warning(
                    "Mobile enrollment attestation=%s reasons=%s user=%s",
                    verdict,
                    reasons,
                    tok_rec.user_id,
                )

            active_for_user = sum(
                1 for d in self._devices.values() if d.user_id == tok_rec.user_id and not d.revoked
            )
            if active_for_user >= self.max_devices_per_user:
                raise MobileEnrollmentError(
                    "device_limit_reached",
                    f"user {tok_rec.user_id} reached max enrolled devices ({self.max_devices_per_user})",
                    409,
                )

            if dev_id in self._devices and not self._devices[dev_id].revoked:
                raise MobileEnrollmentError("device_exists", f"device {dev_id} is already enrolled", 409)

            assigned_ip = self._allocate_ip_locked()
            issued_dt = datetime.fromtimestamp(now, tz=timezone.utc)
            cert_pem, serial_hex, expires_dt = self._ca.issue_client_cert(
                user_id=tok_rec.user_id,
                device_id=dev_id,
                public_key=pub_key,
                lifetime_days=self._cert_lifetime_days,
                now=issued_dt,
            )
            pub_pem = pub_key.public_bytes(
                serialization.Encoding.PEM,
                serialization.PublicFormat.SubjectPublicKeyInfo,
            ).decode("ascii")

            device = MobileDevice(
                device_id=dev_id,
                user_id=tok_rec.user_id,
                device_name=device_name or f"{platform}-{dev_id[:8]}",
                platform=(platform or "android").strip().lower(),
                wg_public_key=wg_key,
                assigned_ip=assigned_ip,
                mtls_public_key_pem=pub_pem,
                cert_serial=serial_hex,
                enrolled_at=now,
                last_seen=now,
                expires_at=expires_dt.timestamp(),
                attestation_verdict=verdict,
                attestation_reasons=reasons,
                key_backing_tier=(key_backing_tier or "software").strip().lower(),
                play_integrity_verdict=None,
            )
            self._devices[dev_id] = device
            self._wg_peers[dev_id] = {
                "public_key": wg_key,
                "allowed_ips": f"{assigned_ip}/32",
            }
            tok_rec.device_id = dev_id
            self._persist_state_locked()

        if self._on_add_wg_peer is not None:
            self._on_add_wg_peer(device)

        return {
            "device_id": device.device_id,
            "user_id": device.user_id,
            "assigned_ip": device.assigned_ip,
            "cert_serial": device.cert_serial,
            "expires_at": device.expires_at,
            "mtls_certificate_pem": cert_pem,
            "ca_certificate_pem": self._ca.ca_cert_pem,
            "attestation_verdict": device.attestation_verdict,
            "key_backing_tier": device.key_backing_tier,
            "wireguard": {
                "assigned_ip": f"{device.assigned_ip}/32",
                "controller_public_key": self._wg_controller_public_key,
                "endpoint": self._wg_endpoint,
                "allowed_ips": list(self._wg_allowed_ips),
            },
        }

    def _verify_client_cert(
        self, cert_pem: str
    ) -> tuple[x509.Certificate, str, str, str]:
        """Verify a client certificate against the Mobile Client CA/validity."""
        if not cert_pem or not cert_pem.strip():
            raise MobileEnrollmentError("mtls_required", "mTLS client certificate is required", 401)
        now_dt = datetime.fromtimestamp(self._now_fn(), tz=timezone.utc)
        cert, user_id, device_id, serial_hex = self._ca.verify_client_cert(cert_pem, now=now_dt)
        public_key = cert.public_key()
        if not isinstance(public_key, ec.EllipticCurvePublicKey) or not isinstance(
            public_key.curve, ec.SECP256R1
        ):
            raise MobileEnrollmentError(
                "invalid_client_cert", "mTLS client certificate must be P-256", 401
            )
        return cert, user_id, device_id, serial_hex

    def _check_device_locked(
        self, user_id: str, device_id: str, serial_hex: str, now_ts: float
    ) -> MobileDevice:
        if serial_hex in self._revoked_serials:
            raise MobileEnrollmentError("cert_revoked", "mTLS certificate has been revoked", 401)
        device = self._devices.get(device_id)
        if device is None or device.user_id != user_id:
            raise MobileEnrollmentError("unknown_device", "enrolled mobile device not found", 401)
        if device.revoked:
            raise MobileEnrollmentError("device_revoked", "mobile device has been revoked", 401)
        if device.cert_serial != serial_hex:
            raise MobileEnrollmentError("cert_superseded", "mTLS certificate is no longer current", 401)
        device.last_seen = now_ts
        return device

    def authenticate_mtls(self, cert_pem: str) -> MobileDevice:
        """Verify an mTLS client certificate against CA, expiry, and revocation blocklist."""
        _, user_id, device_id, serial_hex = self._verify_client_cert(cert_pem)
        now_ts = self._now_fn()
        with self._lock:
            return self._check_device_locked(user_id, device_id, serial_hex, now_ts)

    def renew(
        self,
        *,
        client_cert_pem: str,
        csr_pem: str | None = None,
        mtls_public_key_pem: str | None = None,
        renew_proof: Mapping[str, Any] | str | None = None,
        signature: str | bytes | None = None,
        timestamp: Any = None,
        expires_at: Any = None,
        device_id: str | None = None,
    ) -> dict[str, Any]:
        """Issue a fresh mTLS cert after proof of possession of the current key.

        The caller must present the current client certificate and an ECDSA
        P-256/SHA-256 signature by that certificate's private key over
        :func:`build_renew_proof_payload` for the new CSR. The old certificate is
        revoked only after the replacement has been issued.
        """
        cert, user_id, cert_device_id, old_serial = self._verify_client_cert(client_cert_pem)
        now_ts = self._now_fn()
        now_dt = datetime.fromtimestamp(now_ts, tz=timezone.utc)

        # Authenticate the current certificate (CA, expiry, revocation, device,
        # current-serial) before parsing any renewal material.
        with self._lock:
            self._check_device_locked(user_id, cert_device_id, old_serial, now_ts)

        if not csr_pem or not str(csr_pem).strip():
            raise MobileEnrollmentError(
                "renew_csr_required",
                "a PKCS#10 CSR is required for certificate renewal",
                400,
            )
        new_public_key = _extract_p256_public_key(csr_pem=csr_pem)
        cert_public_key = cert.public_key()
        assert isinstance(cert_public_key, ec.EllipticCurvePublicKey)
        if _spki_der(new_public_key) == _spki_der(cert_public_key):
            raise MobileEnrollmentError(
                "renew_key_unchanged",
                "renewal CSR must contain a new public key",
                400,
            )

        proof = renew_proof if isinstance(renew_proof, Mapping) else None
        if isinstance(renew_proof, (str, bytes)) and signature is None:
            signature = renew_proof
        sig_raw = signature
        proof_timestamp: Any = timestamp
        proof_expires: Any = expires_at
        if proof is not None:
            sig_raw = proof.get("signature", proof.get("signature_base64", sig_raw))
            proof_timestamp = proof.get("timestamp", proof_timestamp)
            proof_expires = proof.get("expires_at", proof.get("expires", proof_expires))
        if sig_raw is None or proof_timestamp is None or proof_expires is None:
            raise MobileEnrollmentError(
                "renew_proof_required",
                "renewal requires a signature, timestamp, and expires_at from the current key",
                401,
            )
        proof_ts = _proof_timestamp(proof_timestamp, "timestamp")
        proof_exp = _proof_timestamp(proof_expires, "expires_at")
        if proof_exp < proof_ts:
            raise MobileEnrollmentError(
                "invalid_renew_proof", "renewal proof expires before its timestamp", 401
            )
        if proof_exp < int(now_ts) or int(now_ts) - proof_ts > MAX_RENEW_PROOF_AGE_SECONDS:
            raise MobileEnrollmentError(
                "renew_proof_expired", "renewal proof has expired", 401
            )
        if proof_exp - proof_ts > MAX_RENEW_PROOF_TTL_SECONDS:
            raise MobileEnrollmentError(
                "invalid_renew_proof", "renewal proof lifetime is too long", 401
            )
        if proof_ts > int(now_ts) + RENEW_PROOF_FUTURE_SKEW_SECONDS:
            raise MobileEnrollmentError(
                "renew_proof_not_yet_valid", "renewal proof timestamp is in the future", 401
            )

        requested_device = (device_id or "").strip()
        if requested_device and requested_device != cert_device_id:
            raise MobileEnrollmentError(
                "renew_device_mismatch",
                "renewal request device does not match the client certificate",
                401,
            )

        payload = build_renew_proof_payload(
            old_cert_fingerprint=cert.fingerprint(hashes.SHA256()).hex(),
            new_spki_sha256=_spki_sha256(new_public_key),
            user_id=user_id,
            device_id=cert_device_id,
            timestamp=proof_ts,
            expires_at=proof_exp,
        )
        proof_signature = _decode_renew_signature(sig_raw)
        try:
            cert_public_key.verify(
                proof_signature,
                payload,
                ec.ECDSA(hashes.SHA256()),
            )
        except (InvalidSignature, ValueError, TypeError) as exc:
            raise MobileEnrollmentError(
                "invalid_renew_proof",
                "renewal proof signature does not verify with the current certificate key",
                401,
            ) from exc

        proof_digest = hashlib.sha256(payload + b"\x00" + proof_signature).hexdigest()
        with self._lock:
            device = self._check_device_locked(
                user_id, cert_device_id, old_serial, now_ts
            )
            if proof_digest in self._used_renew_proofs:
                raise MobileEnrollmentError(
                    "renew_proof_replayed", "renewal proof has already been used", 401
                )

            cert_pem, new_serial, expires_dt = self._ca.issue_client_cert(
                user_id=device.user_id,
                device_id=device.device_id,
                public_key=new_public_key,
                lifetime_days=self._cert_lifetime_days,
                now=now_dt,
            )
            self._used_renew_proofs.add(proof_digest)
            self._revoked_serials.add(old_serial)
            device.cert_serial = new_serial
            device.expires_at = expires_dt.timestamp()
            device.last_seen = now_ts
            device.mtls_public_key_pem = new_public_key.public_bytes(
                serialization.Encoding.PEM,
                serialization.PublicFormat.SubjectPublicKeyInfo,
            ).decode("ascii")
            self._persist_state_locked()

        return {
            "device_id": device.device_id,
            "user_id": device.user_id,
            "cert_serial": new_serial,
            "expires_at": device.expires_at,
            "last_seen": device.last_seen,
            "mtls_certificate_pem": cert_pem,
            "ca_certificate_pem": self._ca.ca_cert_pem,
        }


    def list_devices(self, *, user_id: str | None = None) -> list[dict[str, Any]]:
        with self._lock:
            devices = list(self._devices.values())
            if user_id is not None:
                devices = [d for d in devices if d.user_id == user_id]
            return [d.to_dict() for d in devices]

    def get_device(self, device_id: str) -> MobileDevice:
        with self._lock:
            device = self._devices.get(device_id)
            if device is None:
                raise MobileEnrollmentError("device_not_found", f"mobile device {device_id} not found", 404)
            return device

    def revoke_device(self, device_id: str) -> dict[str, Any]:
        """Immediately revoke device: remove WG peer, blocklist cert serial, drop sessions."""
        now_ts = self._now_fn()
        with self._lock:
            device = self._devices.get(device_id)
            if device is None:
                raise MobileEnrollmentError("device_not_found", f"mobile device {device_id} not found", 404)
            device.revoked = True
            device.revoked_at = now_ts
            self._revoked_serials.add(device.cert_serial)
            self._wg_peers.pop(device_id, None)
            dropped_sessions = sorted(self._active_sessions.pop(device_id, set()))
            self._persist_state_locked()

        if self._on_remove_wg_peer is not None:
            self._on_remove_wg_peer(device)
        if self._on_drop_sessions is not None:
            self._on_drop_sessions(device_id)

        return {
            "ok": True,
            "device_id": device.device_id,
            "revoked": True,
            "revoked_at": now_ts,
            "revoked_serial": device.cert_serial,
            "dropped_sessions": dropped_sessions,
        }

    def onboard_node(
        self,
        *,
        payload: Any = None,
        token: str | None = None,
        node_id: str | None = None,
        machine_class: str | None = None,
        endpoint: str | None = None,
    ) -> dict[str, Any]:
        """Validate a node onboarding token/URI and record the onboarded node/display."""
        parsed_uri: dict[str, str | None] = {}
        raw_payload_str: str | None = None

        if isinstance(payload, str) and payload.strip():
            raw_payload_str = payload.strip()
            if raw_payload_str.lower().startswith("ozma-node-enroll://"):
                parsed_uri = _parse_node_enroll_uri(raw_payload_str)
            elif raw_payload_str.startswith("{"):
                try:
                    payload = json.loads(raw_payload_str)
                except ValueError as exc:
                    raise MobileEnrollmentError("invalid_payload", f"invalid JSON payload: {exc}", 400) from exc
            elif not token:
                raise MobileEnrollmentError(
                    "invalid_payload",
                    "payload must be an ozma-node-enroll://v1/... URI or JSON object",
                    400,
                )

        if isinstance(payload, dict):
            nested = payload.get("payload")
            if isinstance(nested, str) and nested.strip().lower().startswith("ozma-node-enroll://"):
                raw_payload_str = nested.strip()
                parsed_uri = _parse_node_enroll_uri(raw_payload_str)
            token = token or payload.get("token")
            node_id = node_id or payload.get("node_id") or payload.get("name")
            machine_class = (
                machine_class
                or payload.get("machine_class")
                or payload.get("hardware_target")
                or payload.get("target")
            )
            endpoint = endpoint or payload.get("endpoint")

        resolved_token = (token or parsed_uri.get("token") or "").strip()
        if not resolved_token:
            raise MobileEnrollmentError("invalid_token", "onboarding token is required", 400)

        resolved_node_id = (node_id or parsed_uri.get("node_id") or "").strip() or f"node-{uuid.uuid4().hex[:12]}"
        resolved_machine_class = (machine_class or parsed_uri.get("machine_class") or "").strip() or "display-stick"
        resolved_endpoint = (endpoint or parsed_uri.get("endpoint") or "").strip() or None

        now = self._now_fn()
        with self._lock:
            tok_rec = self._consume_token_locked(resolved_token, now)
            existing = self._onboarded_nodes.get(resolved_node_id)
            assigned_ip = existing.assigned_ip if existing is not None else self._allocate_ip_locked()
            node = OnboardedNode(
                node_id=resolved_node_id,
                user_id=tok_rec.user_id,
                machine_class=resolved_machine_class,
                endpoint=resolved_endpoint,
                assigned_ip=assigned_ip,
                onboarded_at=now,
                payload=raw_payload_str,
            )
            self._onboarded_nodes[resolved_node_id] = node
            tok_rec.device_id = resolved_node_id

        return {
            "ok": True,
            "node_id": node.node_id,
            "name": node.node_id,
            "status": "onboarded",
            "machine_class": node.machine_class,
            "endpoint": node.endpoint,
            "assigned_ip": node.assigned_ip,
            "onboarded_at": node.onboarded_at,
        }

    def register_phone_node(
        self,
        *,
        device_id: str,
        mesh_ip: str,
        capabilities: dict[str, Any] | None = None,
        ports: list[dict[str, Any]] | None = None,
        connection: str = "wireguard",
        vendor: str = "Android",
    ) -> dict[str, Any]:
        """Register or update a Phone-as-Node record."""
        cleaned_id = (device_id or "").strip()
        if not cleaned_id:
            raise MobileEnrollmentError("invalid_device_id", "device_id is required", 400)

        cleaned_ip = (mesh_ip or "").strip()
        if not cleaned_ip:
            raise MobileEnrollmentError("invalid_mesh_ip", "mesh_ip is required", 400)
        try:
            ipaddress.ip_address(cleaned_ip)
        except ValueError as exc:
            raise MobileEnrollmentError("invalid_mesh_ip", f"invalid mesh_ip: {exc}", 400) from exc

        if capabilities is not None and not isinstance(capabilities, dict):
            raise MobileEnrollmentError("invalid_capabilities", "capabilities must be an object", 400)
        if ports is not None and not isinstance(ports, list):
            raise MobileEnrollmentError("invalid_ports", "ports must be a list", 400)

        now = self._now_fn()
        with self._lock:
            existing = self._phone_nodes.get(cleaned_id)
            registered_at = existing.registered_at if existing is not None else now
            record = PhoneNode(
                device_id=cleaned_id,
                mesh_ip=cleaned_ip,
                capabilities=dict(capabilities or {}),
                ports=list(ports or []),
                connection=(connection or "wireguard").strip() or "wireguard",
                vendor=(vendor or "Android").strip() or "Android",
                registered_at=registered_at,
                updated_at=now,
                frames_received=existing.frames_received if existing is not None else 0,
                bytes_received=existing.bytes_received if existing is not None else 0,
                last_seq=existing.last_seq if existing is not None else None,
                last_audio_at=existing.last_audio_at if existing is not None else None,
                video_frames_received=(
                    existing.video_frames_received if existing is not None else 0
                ),
                video_bytes_received=(
                    existing.video_bytes_received if existing is not None else 0
                ),
                last_video_seq=existing.last_video_seq if existing is not None else None,
                last_video_at=existing.last_video_at if existing is not None else None,
                last_video_width=existing.last_video_width if existing is not None else None,
                last_video_height=existing.last_video_height if existing is not None else None,
                last_video_codec=existing.last_video_codec if existing is not None else None,
                last_video_frame=existing.last_video_frame if existing is not None else None,
            )
            self._phone_nodes[cleaned_id] = record

        return {
            "ok": True,
            "node_id": record.device_id,
            "device_id": record.device_id,
            "mesh_ip": record.mesh_ip,
            "capabilities": dict(record.capabilities),
            "ports": list(record.ports),
            "registered_at": record.registered_at,
            "updated_at": record.updated_at,
        }

    @staticmethod
    def _decode_bounded_base64_payload(
        payload_b64: Any,
        *,
        field_name: str,
        max_bytes: int,
        invalid_code: str,
        too_large_code: str,
    ) -> bytes:
        """Validate and decode a non-empty bounded base64 frame payload."""
        if not isinstance(payload_b64, str) or not payload_b64.strip():
            raise MobileEnrollmentError(invalid_code, f"{field_name} is required", 400)

        cleaned_b64 = payload_b64.strip()
        if len(cleaned_b64) > max_bytes * 2:
            raise MobileEnrollmentError(
                too_large_code,
                f"{field_name} exceeds maximum frame size ({max_bytes} bytes)",
                400,
            )

        try:
            decoded = base64.b64decode(cleaned_b64, validate=True)
        except (binascii.Error, ValueError) as exc:
            raise MobileEnrollmentError(
                invalid_code, f"invalid base64 {field_name}: {exc}", 400
            ) from exc

        if not decoded:
            raise MobileEnrollmentError(
                invalid_code, f"{field_name} decoded to empty payload", 400
            )

        if len(decoded) > max_bytes:
            raise MobileEnrollmentError(
                too_large_code,
                f"decoded frame exceeds {max_bytes} bytes",
                400,
            )

        return decoded

    @staticmethod
    def _default_doorbell_state() -> dict[str, Any]:
        return {
            "state": "idle",
            "talkback_active": False,
            "unlocked": False,
            "last_event_at": None,
        }

    def _get_doorbell_state_locked(self, node_id: str) -> dict[str, Any]:
        state = self._doorbell_states.get(node_id)
        if state is None:
            return self._default_doorbell_state()
        return dict(state)

    def _validate_audio_frame(
        self,
        node_id: str,
        *,
        sample_rate_hz: Any,
        channels: Any,
        pcm_base64: Any,
        seq: Any = None,
    ) -> tuple[str, int, int, int | None, bytes]:
        cleaned_id = (node_id or "").strip()
        if not cleaned_id:
            raise MobileEnrollmentError("invalid_node_id", "node_id is required", 400)

        if (
            not isinstance(sample_rate_hz, int)
            or isinstance(sample_rate_hz, bool)
            or sample_rate_hz < MIN_PHONE_AUDIO_SAMPLE_RATE_HZ
            or sample_rate_hz > MAX_PHONE_AUDIO_SAMPLE_RATE_HZ
        ):
            raise MobileEnrollmentError(
                "invalid_sample_rate",
                (
                    "sample_rate_hz must be an integer between "
                    f"{MIN_PHONE_AUDIO_SAMPLE_RATE_HZ} and {MAX_PHONE_AUDIO_SAMPLE_RATE_HZ}"
                ),
                400,
            )

        if (
            not isinstance(channels, int)
            or isinstance(channels, bool)
            or channels not in VALID_PHONE_AUDIO_CHANNELS
        ):
            raise MobileEnrollmentError("invalid_channels", "channels must be 1 or 2", 400)

        if seq is not None and (not isinstance(seq, int) or isinstance(seq, bool) or seq < 0):
            raise MobileEnrollmentError("invalid_seq", "seq must be a non-negative integer", 400)

        pcm_bytes = self._decode_bounded_base64_payload(
            pcm_base64,
            field_name="pcm_base64",
            max_bytes=MAX_PHONE_AUDIO_FRAME_BYTES,
            invalid_code="invalid_audio_payload",
            too_large_code="audio_payload_too_large",
        )
        return cleaned_id, sample_rate_hz, channels, seq, pcm_bytes

    def _validate_video_frame(
        self,
        node_id: str,
        *,
        width: Any,
        height: Any,
        codec: Any,
        frame_base64: Any,
        seq: Any = None,
    ) -> tuple[str, int, int, str, int | None, bytes]:
        cleaned_id = (node_id or "").strip()
        if not cleaned_id:
            raise MobileEnrollmentError("invalid_node_id", "node_id is required", 400)

        for dim_name, dim_val in (("width", width), ("height", height)):
            if (
                not isinstance(dim_val, int)
                or isinstance(dim_val, bool)
                or dim_val < MIN_PHONE_VIDEO_DIMENSION
                or dim_val > MAX_PHONE_VIDEO_DIMENSION
            ):
                raise MobileEnrollmentError(
                    "invalid_video_dimensions",
                    (
                        f"{dim_name} must be an integer between "
                        f"{MIN_PHONE_VIDEO_DIMENSION} and {MAX_PHONE_VIDEO_DIMENSION}"
                    ),
                    400,
                )

        if not isinstance(codec, str) or codec.strip().lower() not in VALID_PHONE_VIDEO_CODECS:
            raise MobileEnrollmentError(
                "invalid_video_codec",
                "codec must be one of: jpeg, h264, h265",
                400,
            )
        normalized_codec = codec.strip().lower()

        if seq is not None and (not isinstance(seq, int) or isinstance(seq, bool) or seq < 0):
            raise MobileEnrollmentError("invalid_seq", "seq must be a non-negative integer", 400)

        frame_bytes = self._decode_bounded_base64_payload(
            frame_base64,
            field_name="frame_base64",
            max_bytes=MAX_PHONE_VIDEO_FRAME_BYTES,
            invalid_code="invalid_video_payload",
            too_large_code="video_payload_too_large",
        )
        return cleaned_id, width, height, normalized_codec, seq, frame_bytes

    def ingest_phone_audio(
        self,
        node_id: str,
        *,
        sample_rate_hz: Any,
        channels: Any,
        pcm_base64: Any,
        seq: Any = None,
    ) -> dict[str, Any]:
        """Validate and record a bounded Phone-as-Node PCM audio uplink frame."""
        cleaned_id, _, _, parsed_seq, pcm_bytes = self._validate_audio_frame(
            node_id,
            sample_rate_hz=sample_rate_hz,
            channels=channels,
            pcm_base64=pcm_base64,
            seq=seq,
        )

        now = self._now_fn()
        with self._lock:
            phone = self._phone_nodes.get(cleaned_id)
            if phone is None:
                raise MobileEnrollmentError(
                    "phone_node_not_found", f"phone node {cleaned_id} not found", 404
                )
            phone.frames_received += 1
            phone.bytes_received += len(pcm_bytes)
            if parsed_seq is not None:
                phone.last_seq = parsed_seq
            phone.last_audio_at = now
            phone.updated_at = now
            frames_received = phone.frames_received
            bytes_received = phone.bytes_received
            last_seq = phone.last_seq

        return {
            "ok": True,
            "node_id": cleaned_id,
            "frames_received": frames_received,
            "bytes_received": bytes_received,
            "last_seq": last_seq,
        }

    def ingest_phone_audio_downlink(
        self,
        node_id: str,
        *,
        sample_rate_hz: Any,
        channels: Any,
        pcm_base64: Any,
        seq: Any = None,
    ) -> dict[str, Any]:
        """Validate and buffer a bounded operator-to-phone PCM audio downlink frame."""
        cleaned_id, parsed_rate, parsed_channels, parsed_seq, pcm_bytes = self._validate_audio_frame(
            node_id,
            sample_rate_hz=sample_rate_hz,
            channels=channels,
            pcm_base64=pcm_base64,
            seq=seq,
        )

        now = self._now_fn()
        with self._lock:
            phone = self._phone_nodes.get(cleaned_id)
            if phone is None:
                raise MobileEnrollmentError(
                    "phone_node_not_found", f"phone node {cleaned_id} not found", 404
                )
            entry = self._phone_audio_downlink.setdefault(
                cleaned_id,
                {
                    "frames_sent": 0,
                    "bytes_sent": 0,
                    "last_seq": None,
                    "last_audio_at": None,
                    "sample_rate_hz": None,
                    "channels": None,
                    "last_frame": None,
                },
            )
            entry["frames_sent"] += 1
            entry["bytes_sent"] += len(pcm_bytes)
            if parsed_seq is not None:
                entry["last_seq"] = parsed_seq
            entry["last_audio_at"] = now
            entry["sample_rate_hz"] = parsed_rate
            entry["channels"] = parsed_channels
            entry["last_frame"] = pcm_bytes
            phone.updated_at = now
            frames_sent = entry["frames_sent"]
            bytes_sent = entry["bytes_sent"]
            last_seq = entry["last_seq"]

        return {
            "ok": True,
            "node_id": cleaned_id,
            "frames_sent": frames_sent,
            "bytes_sent": bytes_sent,
            "last_seq": last_seq,
        }

    def get_phone_audio_downlink_latest(self, node_id: str) -> tuple[bytes, str, dict[str, str]]:
        """Return the latest operator-to-phone PCM audio downlink frame and headers."""
        cleaned_id = (node_id or "").strip()
        if not cleaned_id:
            raise MobileEnrollmentError("invalid_node_id", "node_id is required", 400)

        with self._lock:
            phone = self._phone_nodes.get(cleaned_id)
            if phone is None:
                raise MobileEnrollmentError(
                    "phone_node_not_found", f"phone node {cleaned_id} not found", 404
                )
            entry = self._phone_audio_downlink.get(cleaned_id)
            if entry is None or entry.get("last_frame") is None:
                raise MobileEnrollmentError(
                    "audio_frame_not_found",
                    f"no audio downlink frame sent yet for phone node {cleaned_id}",
                    404,
                )
            pcm_bytes = entry["last_frame"]
            headers = {
                "X-Sample-Rate-Hz": str(entry["sample_rate_hz"]),
                "X-Channels": str(entry["channels"]),
                "X-Frames-Sent": str(entry["frames_sent"]),
            }
            if entry["last_seq"] is not None:
                headers["X-Seq"] = str(entry["last_seq"])

        return pcm_bytes, "application/octet-stream", headers

    def get_phone_status(self, node_id: str) -> dict[str, Any]:
        """Return registered PhoneNode metadata, uplink/downlink counters, and doorbell state."""
        cleaned_id = (node_id or "").strip()
        if not cleaned_id:
            raise MobileEnrollmentError("invalid_node_id", "node_id is required", 400)

        with self._lock:
            phone = self._phone_nodes.get(cleaned_id)
            if phone is None:
                raise MobileEnrollmentError(
                    "phone_node_not_found", f"phone node {cleaned_id} not found", 404
                )
            data = phone.to_dict()
            audio_dl = self._phone_audio_downlink.get(cleaned_id, {})
            video_dl = self._phone_video_downlink.get(cleaned_id, {})
            doorbell = self._get_doorbell_state_locked(cleaned_id)

        return {
            "ok": True,
            **data,
            "audio_downlink_frames": audio_dl.get("frames_sent", 0),
            "audio_downlink_bytes": audio_dl.get("bytes_sent", 0),
            "last_audio_downlink_seq": audio_dl.get("last_seq"),
            "last_audio_downlink_at": audio_dl.get("last_audio_at"),
            "video_downlink_frames": video_dl.get("frames_sent", 0),
            "video_downlink_bytes": video_dl.get("bytes_sent", 0),
            "last_video_downlink_seq": video_dl.get("last_seq"),
            "last_video_downlink_at": video_dl.get("last_video_at"),
            "last_video_downlink_width": video_dl.get("width"),
            "last_video_downlink_height": video_dl.get("height"),
            "last_video_downlink_codec": video_dl.get("codec"),
            "doorbell": doorbell,
        }

    def ingest_phone_video(
        self,
        node_id: str,
        *,
        width: Any,
        height: Any,
        codec: Any,
        frame_base64: Any,
        seq: Any = None,
    ) -> dict[str, Any]:
        """Validate and record a bounded Phone-as-Node video/camera uplink frame."""
        cleaned_id, parsed_width, parsed_height, normalized_codec, parsed_seq, frame_bytes = (
            self._validate_video_frame(
                node_id,
                width=width,
                height=height,
                codec=codec,
                frame_base64=frame_base64,
                seq=seq,
            )
        )

        now = self._now_fn()
        with self._lock:
            phone = self._phone_nodes.get(cleaned_id)
            if phone is None:
                raise MobileEnrollmentError(
                    "phone_node_not_found", f"phone node {cleaned_id} not found", 404
                )
            phone.video_frames_received += 1
            phone.video_bytes_received += len(frame_bytes)
            if parsed_seq is not None:
                phone.last_video_seq = parsed_seq
            phone.last_video_at = now
            phone.last_video_width = parsed_width
            phone.last_video_height = parsed_height
            phone.last_video_codec = normalized_codec
            phone.last_video_frame = frame_bytes
            phone.updated_at = now
            video_frames_received = phone.video_frames_received
            video_bytes_received = phone.video_bytes_received
            last_video_seq = phone.last_video_seq

        return {
            "ok": True,
            "node_id": cleaned_id,
            "video_frames_received": video_frames_received,
            "video_bytes_received": video_bytes_received,
            "last_video_seq": last_video_seq,
        }

    def get_phone_video_latest(self, node_id: str) -> tuple[bytes, str]:
        """Return the latest video frame bytes and media type for a PhoneNode."""
        cleaned_id = (node_id or "").strip()
        if not cleaned_id:
            raise MobileEnrollmentError("invalid_node_id", "node_id is required", 400)

        with self._lock:
            phone = self._phone_nodes.get(cleaned_id)
            if phone is None:
                raise MobileEnrollmentError(
                    "phone_node_not_found", f"phone node {cleaned_id} not found", 404
                )
            if phone.last_video_frame is None:
                raise MobileEnrollmentError(
                    "video_frame_not_found",
                    f"no video frame received yet for phone node {cleaned_id}",
                    404,
                )
            frame_bytes = phone.last_video_frame
            codec = phone.last_video_codec

        media_type = "image/jpeg" if codec == "jpeg" else "application/octet-stream"
        return frame_bytes, media_type

    def ingest_phone_video_downlink(
        self,
        node_id: str,
        *,
        width: Any,
        height: Any,
        codec: Any,
        frame_base64: Any,
        seq: Any = None,
    ) -> dict[str, Any]:
        """Validate and buffer a bounded operator-to-phone video downlink frame."""
        cleaned_id, parsed_width, parsed_height, normalized_codec, parsed_seq, frame_bytes = (
            self._validate_video_frame(
                node_id,
                width=width,
                height=height,
                codec=codec,
                frame_base64=frame_base64,
                seq=seq,
            )
        )

        now = self._now_fn()
        with self._lock:
            phone = self._phone_nodes.get(cleaned_id)
            if phone is None:
                raise MobileEnrollmentError(
                    "phone_node_not_found", f"phone node {cleaned_id} not found", 404
                )
            entry = self._phone_video_downlink.setdefault(
                cleaned_id,
                {
                    "frames_sent": 0,
                    "bytes_sent": 0,
                    "last_seq": None,
                    "last_video_at": None,
                    "width": None,
                    "height": None,
                    "codec": None,
                    "last_frame": None,
                },
            )
            entry["frames_sent"] += 1
            entry["bytes_sent"] += len(frame_bytes)
            if parsed_seq is not None:
                entry["last_seq"] = parsed_seq
            entry["last_video_at"] = now
            entry["width"] = parsed_width
            entry["height"] = parsed_height
            entry["codec"] = normalized_codec
            entry["last_frame"] = frame_bytes
            phone.updated_at = now
            frames_sent = entry["frames_sent"]
            bytes_sent = entry["bytes_sent"]
            last_seq = entry["last_seq"]

        return {
            "ok": True,
            "node_id": cleaned_id,
            "video_frames_sent": frames_sent,
            "video_bytes_sent": bytes_sent,
            "last_video_seq": last_seq,
        }

    def get_phone_video_downlink_latest(self, node_id: str) -> tuple[bytes, str]:
        """Return the latest operator-to-phone video downlink frame bytes and media type."""
        cleaned_id = (node_id or "").strip()
        if not cleaned_id:
            raise MobileEnrollmentError("invalid_node_id", "node_id is required", 400)

        with self._lock:
            phone = self._phone_nodes.get(cleaned_id)
            if phone is None:
                raise MobileEnrollmentError(
                    "phone_node_not_found", f"phone node {cleaned_id} not found", 404
                )
            entry = self._phone_video_downlink.get(cleaned_id)
            if entry is None or entry.get("last_frame") is None:
                raise MobileEnrollmentError(
                    "video_frame_not_found",
                    f"no video downlink frame sent yet for phone node {cleaned_id}",
                    404,
                )
            frame_bytes = entry["last_frame"]
            codec = entry["codec"]

        media_type = "image/jpeg" if codec == "jpeg" else "application/octet-stream"
        return frame_bytes, media_type

    def enqueue_agent_approval(
        self,
        action_summary: str,
        *,
        agent_name: str = "ozma-agent",
        workstation: str = "",
        approval_id: str | None = None,
        action_type: str = "",
    ) -> dict[str, Any]:
        """Queue a pending agent approval for mobile/controller review."""
        return self._agent_queue.enqueue(
            action_summary,
            agent_name=agent_name,
            workstation=workstation,
            approval_id=approval_id,
            action_type=action_type,
        ).to_dict()

    def list_pending_agent_approvals(self) -> list[dict[str, Any]]:
        """List all pending agent approvals."""
        return self._agent_queue.list_pending()

    def decide_agent_approval(
        self,
        approval_id: str,
        decision: str,
        *,
        decided_by: str | None = None,
    ) -> dict[str, Any]:
        """Apply an approval decision (`approve`, `deny`, `always_allow`)."""
        return self._agent_queue.decide(approval_id, decision, decided_by=decided_by)

    def get_agent_status(self) -> dict[str, Any]:
        """Return current agent pause/resume and pending approval status."""
        return self._agent_queue.status()

    def set_agent_paused(self, paused: bool, *, actor: str | None = None) -> dict[str, Any]:
        """Pause or resume agent execution."""
        return self._agent_queue.set_paused(paused, actor=actor)

    @staticmethod
    def _ir_node(
        node_id: str,
        *,
        x: int,
        y: int,
        width: int,
        height: int,
        role: str,
        label: str | None = None,
        value: str | None = None,
        interactive: bool = False,
        focused: bool = False,
        children: list[dict[str, Any]] | None = None,
    ) -> dict[str, Any]:
        node: dict[str, Any] = {
            "id": node_id,
            "bounds": {"x": x, "y": y, "width": width, "height": height},
            "role": role,
            "source": "composite",
            "interactive": interactive,
            "focused": focused,
        }
        if label is not None:
            node["label"] = label
        if value is not None:
            node["value"] = value
        if children:
            node["children"] = children
        return node

    def build_fleet_display_ir(self) -> dict[str, Any]:
        """Build a PhysicalScene Display IR payload for the fleet dashboard."""
        with self._lock:
            onboarded = list(self._onboarded_nodes.values())
            phones = list(self._phone_nodes.values())
        agent_status = self._agent_queue.status()
        pending_count = int(agent_status.get("pending_count", 0))
        paused = bool(agent_status.get("paused", False))
        total_nodes = len(onboarded) + len(phones)

        fleet_card = self._ir_node(
            "fleet-summary-card",
            x=0,
            y=0,
            width=1080,
            height=220,
            role="card",
            label="Ozma Fleet Summary",
            children=[
                self._ir_node(
                    "fleet-status-row",
                    x=16,
                    y=40,
                    width=1048,
                    height=44,
                    role="row",
                    children=[
                        self._ir_node(
                            "fleet-status-badge",
                            x=16,
                            y=40,
                            width=240,
                            height=36,
                            role="text",
                            label="Controller Status",
                            value="paused" if paused else "online",
                        ),
                        self._ir_node(
                            "fleet-nodes-count",
                            x=272,
                            y=40,
                            width=320,
                            height=36,
                            role="text",
                            label="Registered Nodes",
                            value=f"{total_nodes} ({len(onboarded)} onboarded, {len(phones)} mobile)",
                        ),
                        self._ir_node(
                            "fleet-pending-approvals",
                            x=608,
                            y=40,
                            width=260,
                            height=36,
                            role="text",
                            label="Pending Approvals",
                            value=str(pending_count),
                        ),
                    ],
                ),
                self._ir_node(
                    "fleet-actions-row",
                    x=16,
                    y=104,
                    width=1048,
                    height=48,
                    role="row",
                    children=[
                        self._ir_node(
                            "fleet-action-refresh",
                            x=16,
                            y=104,
                            width=180,
                            height=40,
                            role="button",
                            label="Refresh Fleet",
                            interactive=True,
                            focused=False,
                        ),
                        self._ir_node(
                            "fleet-action-toggle-pause",
                            x=212,
                            y=104,
                            width=200,
                            height=40,
                            role="button",
                            label="Resume Agent" if paused else "Pause Agent",
                            interactive=True,
                            focused=True,
                        ),
                    ],
                ),
            ],
        )

        nodes: list[dict[str, Any]] = [fleet_card]
        y_offset = 236
        for item in onboarded:
            nodes.append(
                self._node_summary_card(
                    node_id=item.node_id,
                    title=f"Node {item.node_id}",
                    status="online",
                    detail=f"{item.machine_class} • {item.mesh_ip}",
                    y=y_offset,
                )
            )
            y_offset += 156
        for phone in phones:
            nodes.append(
                self._node_summary_card(
                    node_id=phone.device_id,
                    title=f"Mobile {phone.device_id}",
                    status="online",
                    detail=f"{phone.vendor} • {phone.mesh_ip}",
                    y=y_offset,
                )
            )
            y_offset += 156

        return {
            "schema": "org.ozma.physical-scene/1",
            "viewport": {"x": 0, "y": 0, "width": 1080, "height": max(420, y_offset + 24)},
            "nodes": nodes,
        }

    def _node_summary_card(
        self,
        *,
        node_id: str,
        title: str,
        status: str,
        detail: str,
        y: int,
    ) -> dict[str, Any]:
        return self._ir_node(
            f"node-card-{node_id}",
            x=0,
            y=y,
            width=1080,
            height=140,
            role="card",
            label=title,
            value=detail,
            children=[
                self._ir_node(
                    f"node-status-{node_id}",
                    x=16,
                    y=y + 48,
                    width=240,
                    height=32,
                    role="text",
                    label="Status",
                    value=status,
                ),
                self._ir_node(
                    f"node-actions-{node_id}",
                    x=16,
                    y=y + 88,
                    width=1048,
                    height=40,
                    role="row",
                    children=[
                        self._ir_node(
                            f"node-action-inspect-{node_id}",
                            x=16,
                            y=y + 88,
                            width=180,
                            height=36,
                            role="button",
                            label="Inspect Node",
                            interactive=True,
                            focused=True,
                        ),
                        self._ir_node(
                            f"node-action-kvm-{node_id}",
                            x=212,
                            y=y + 88,
                            width=180,
                            height=36,
                            role="button",
                            label="Open KVM",
                            interactive=True,
                            focused=False,
                        ),
                    ],
                ),
            ],
        )

    def _doorbell_widget_card(
        self,
        *,
        node_id: str,
        doorbell_state: dict[str, Any],
        uplink_video_frames: int,
        uplink_audio_frames: int,
        downlink_video_frames: int,
        downlink_audio_frames: int,
        y: int,
    ) -> dict[str, Any]:
        raw_state = doorbell_state.get("state", "idle")
        status_label = {
            "idle": "Idle",
            "ringing": "Ringing",
            "active": "Two-Way Active",
        }.get(raw_state, "Idle")
        talkback_active = bool(doorbell_state.get("talkback_active", False))
        unlocked = bool(doorbell_state.get("unlocked", False))

        return self._ir_node(
            "doorbell-widget-card",
            x=0,
            y=y,
            width=1080,
            height=220,
            role="card",
            label="Two-Way Video Doorbell",
            value=f"Doorbell {node_id}",
            children=[
                self._ir_node(
                    "doorbell-status-row",
                    x=16,
                    y=y + 44,
                    width=1048,
                    height=36,
                    role="row",
                    children=[
                        self._ir_node(
                            "doorbell-status-badge",
                            x=16,
                            y=y + 44,
                            width=260,
                            height=36,
                            role="text",
                            label="Doorbell Status",
                            value=status_label,
                        ),
                        self._ir_node(
                            "doorbell-talkback-badge",
                            x=292,
                            y=y + 44,
                            width=220,
                            height=36,
                            role="text",
                            label="Talkback",
                            value="On" if talkback_active else "Off",
                        ),
                        self._ir_node(
                            "doorbell-lock-badge",
                            x=528,
                            y=y + 44,
                            width=220,
                            height=36,
                            role="text",
                            label="Door Lock",
                            value="Unlocked" if unlocked else "Locked",
                        ),
                    ],
                ),
                self._ir_node(
                    "doorbell-metrics-row",
                    x=16,
                    y=y + 92,
                    width=1048,
                    height=36,
                    role="row",
                    children=[
                        self._ir_node(
                            "doorbell-uplink-metrics",
                            x=16,
                            y=y + 92,
                            width=420,
                            height=36,
                            role="text",
                            label="Uplink Frames",
                            value=f"video={uplink_video_frames} audio={uplink_audio_frames}",
                        ),
                        self._ir_node(
                            "doorbell-downlink-metrics",
                            x=452,
                            y=y + 92,
                            width=420,
                            height=36,
                            role="text",
                            label="Downlink Frames",
                            value=f"video={downlink_video_frames} audio={downlink_audio_frames}",
                        ),
                    ],
                ),
                self._ir_node(
                    "doorbell-actions-row",
                    x=16,
                    y=y + 144,
                    width=1048,
                    height=44,
                    role="row",
                    children=[
                        self._ir_node(
                            "doorbell-ring",
                            x=16,
                            y=y + 144,
                            width=160,
                            height=40,
                            role="button",
                            label="Ring",
                            interactive=True,
                            focused=(raw_state == "idle"),
                        ),
                        self._ir_node(
                            "doorbell-answer",
                            x=192,
                            y=y + 144,
                            width=160,
                            height=40,
                            role="button",
                            label="Answer",
                            interactive=True,
                            focused=(raw_state == "ringing"),
                        ),
                        self._ir_node(
                            "doorbell-talk",
                            x=368,
                            y=y + 144,
                            width=160,
                            height=40,
                            role="button",
                            label="Mute Mic" if talkback_active else "Talk",
                            interactive=True,
                            focused=(raw_state == "active" and not talkback_active),
                        ),
                        self._ir_node(
                            "doorbell-unlock",
                            x=544,
                            y=y + 144,
                            width=160,
                            height=40,
                            role="button",
                            label="Lock" if unlocked else "Unlock",
                            interactive=True,
                            focused=False,
                        ),
                        self._ir_node(
                            "doorbell-hangup",
                            x=720,
                            y=y + 144,
                            width=160,
                            height=40,
                            role="button",
                            label="Hang Up",
                            interactive=True,
                            focused=(raw_state == "active" and talkback_active),
                        ),
                    ],
                ),
            ],
        )

    def build_node_display_ir(self, node_id: str) -> dict[str, Any]:
        """Build a PhysicalScene Display IR payload for a specific node."""
        cleaned_id = (node_id or "").strip()
        if not cleaned_id:
            raise MobileEnrollmentError("invalid_node_id", "node_id is required", 400)

        with self._lock:
            onboarded = self._onboarded_nodes.get(cleaned_id)
            phone = self._phone_nodes.get(cleaned_id)
            device = self._devices.get(cleaned_id)
            doorbell_state = self._get_doorbell_state_locked(cleaned_id)
            audio_dl = self._phone_audio_downlink.get(cleaned_id, {})
            video_dl = self._phone_video_downlink.get(cleaned_id, {})

        if onboarded is not None:
            status = "online"
            detail = f"{onboarded.machine_class} • {onboarded.mesh_ip}"
        elif phone is not None:
            status = "online"
            detail = f"{phone.vendor} • {phone.mesh_ip}"
        elif device is not None:
            status = "revoked" if device.revoked else "enrolled"
            detail = f"{device.platform} • {device.mesh_ip}"
        else:
            status = "ready"
            detail = f"Controller node {cleaned_id}"

        card = self._node_summary_card(
            node_id=cleaned_id,
            title=f"Node {cleaned_id}",
            status=status,
            detail=detail,
            y=0,
        )
        nodes: list[dict[str, Any]] = [card]
        viewport_height = 360

        is_doorbell_or_phone = phone is not None or cleaned_id.startswith(("doorbell", "phone"))
        if is_doorbell_or_phone:
            nodes.append(
                self._doorbell_widget_card(
                    node_id=cleaned_id,
                    doorbell_state=doorbell_state,
                    uplink_video_frames=phone.video_frames_received if phone is not None else 0,
                    uplink_audio_frames=phone.frames_received if phone is not None else 0,
                    downlink_video_frames=int(video_dl.get("frames_sent", 0)),
                    downlink_audio_frames=int(audio_dl.get("frames_sent", 0)),
                    y=156,
                )
            )
            viewport_height = 400

        return {
            "schema": "org.ozma.physical-scene/1",
            "node_id": cleaned_id,
            "viewport": {"x": 0, "y": 0, "width": 1080, "height": viewport_height},
            "nodes": nodes,
        }

    def record_display_ir_action(
        self,
        *,
        action_id: str,
        node_id: str = "",
        actor: str | None = None,
    ) -> dict[str, Any]:
        """Record and acknowledge an interactive Display IR button action."""
        cleaned_action = (action_id or "").strip()
        if not cleaned_action:
            raise MobileEnrollmentError("invalid_action", "action_id is required", 400)
        cleaned_node = (node_id or "").strip()
        now = self._now_fn()
        recorded_at = _utc_now(lambda: now).isoformat()
        entry = {
            "action_id": cleaned_action,
            "node_id": cleaned_node,
            "actor": actor,
            "recorded_at": recorded_at,
        }
        doorbell_actions = {
            "doorbell-ring",
            "doorbell-answer",
            "doorbell-talk",
            "doorbell-unlock",
            "doorbell-hangup",
        }
        updated_doorbell: dict[str, Any] | None = None
        with self._lock:
            self._display_ir_actions.append(entry)
            if cleaned_node and cleaned_action in doorbell_actions:
                db_state = self._doorbell_states.setdefault(
                    cleaned_node, self._default_doorbell_state()
                )
                if cleaned_action == "doorbell-ring":
                    db_state["state"] = "ringing"
                    db_state["talkback_active"] = False
                elif cleaned_action == "doorbell-answer":
                    db_state["state"] = "active"
                elif cleaned_action == "doorbell-talk":
                    if db_state["state"] == "idle":
                        db_state["state"] = "active"
                    db_state["talkback_active"] = not bool(db_state["talkback_active"])
                elif cleaned_action == "doorbell-unlock":
                    db_state["unlocked"] = True
                elif cleaned_action == "doorbell-hangup":
                    db_state["state"] = "idle"
                    db_state["talkback_active"] = False
                    db_state["unlocked"] = False
                db_state["last_event_at"] = now
                updated_doorbell = dict(db_state)

        result: dict[str, Any] = {
            "ok": True,
            "action_id": cleaned_action,
            "node_id": cleaned_node,
            "recorded_at": recorded_at,
        }
        if updated_doorbell is not None:
            result["doorbell_state"] = updated_doorbell
        return result

    def list_display_ir_actions(self) -> list[dict[str, Any]]:
        """Return recorded Display IR actions."""
        with self._lock:
            return [dict(item) for item in self._display_ir_actions]


def _extract_client_cert_pem(
    request: Request,
    *,
    trusted_proxy_networks: Sequence[ipaddress._BaseNetwork] = (),
) -> str:
    """Extract an mTLS client certificate from a trusted server-side source.

    Accepted sources are the ASGI TLS extension, a raw ``ssl_object``/
    transport peer certificate, or ``request.state.mtls_cert_pem`` set by
    server-side middleware. Proxy headers are honoured **only** when the TCP
    peer address matches ``OZMA_TRUST_CLIENT_CERT_PROXY``; in the default
    configuration they are ignored entirely.
    """
    cert = _tls_peer_certificate(request)
    if cert:
        return cert

    header_value = ""
    for header in CLIENT_CERT_PROXY_HEADERS:
        raw = request.headers.get(header)
        if raw:
            header_value = raw
            break
    if not header_value:
        return ""

    client_ip = _client_ip(request)
    trusted = bool(client_ip is not None and trusted_proxy_networks and any(
        client_ip in network for network in trusted_proxy_networks
    ))
    if not trusted:
        if trusted_proxy_networks:
            raise MobileEnrollmentError(
                "untrusted_client_cert_source",
                "client certificate header is only accepted from a configured trusted proxy",
                401,
            )
        # Default path: ignore spoofable headers entirely.
        return ""

    cert = _normalise_client_cert(header_value)
    if not cert:
        raise MobileEnrollmentError(
            "invalid_client_cert", "trusted proxy supplied an invalid client certificate", 401
        )
    return cert



def _require_auth_ctx(request: Request) -> AuthContext:
    ctx = getattr(request.state, "auth", None)
    if ctx is None or not getattr(ctx, "authenticated", False):
        raise HTTPException(status_code=401, detail={"code": "unauthenticated", "message": "Authentication required"})
    return ctx


def _is_admin(ctx: AuthContext) -> bool:
    return SCOPE_ADMIN in (ctx.scopes or []) or ctx.auth_method == "none"


def build_router(manager: MobileEnrollmentManager) -> APIRouter:
    """Build `/api/v1/mobile/*`, `/api/v1/nodes/*`, `/api/v1/agent/*`, `/api/v1/approvals/*`, and `/api/v1/display/*` routes."""
    root = APIRouter()
    router = APIRouter(prefix="/api/v1/mobile", tags=["mobile"])
    nodes_router = APIRouter(prefix="/api/v1/nodes", tags=["nodes"])
    agent_router = APIRouter(prefix="/api/v1/agent", tags=["agent"])
    approvals_router = APIRouter(prefix="/api/v1/approvals", tags=["approvals"])
    display_router = APIRouter(prefix="/api/v1/display", tags=["display"])

    @router.post("/enrollment-tokens", status_code=201)
    def create_enrollment_token(request: Request, body: dict[str, Any] = Body(default={})) -> dict[str, Any]:
        ctx = _require_auth_ctx(request)
        requested_user = str(body.get("user_id") or ctx.user_id or "admin").strip()
        if not _is_admin(ctx) and ctx.user_id and requested_user != ctx.user_id:
            raise HTTPException(status_code=403, detail={"code": "forbidden", "message": "Cannot create token for another user"})
        try:
            return manager.create_enrollment_token(
                user_id=requested_user,
                endpoint=body.get("endpoint"),
                ttl_seconds=body.get("ttl_seconds"),
            )
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    @router.post("/enroll", status_code=201)
    def enroll_mobile_device(body: dict[str, Any] = Body(...)) -> dict[str, Any]:
        try:
            return manager.enroll(
                token=str(body.get("token") or ""),
                wg_public_key=str(body.get("wg_public_key") or ""),
                mtls_public_key_pem=body.get("mtls_public_key_pem"),
                csr_pem=body.get("csr_pem"),
                device_id=body.get("device_id"),
                device_name=str(body.get("device_name") or ""),
                platform=str(body.get("platform") or "android"),
                key_backing_tier=str(body.get("key_backing_tier") or "software"),
                attestation_token=body.get("attestation_token"),
                key_attestation=body.get("key_attestation"),
                play_integrity_verdict=body.get("play_integrity_verdict"),
            )
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    @router.post("/renew")
    def renew_mobile_cert(request: Request, body: dict[str, Any] = Body(default={})) -> dict[str, Any]:
        try:
            cert_pem = _extract_client_cert_pem(
                request,
                trusted_proxy_networks=manager.trusted_client_cert_proxies,
            )
            return manager.renew(
                client_cert_pem=cert_pem,
                csr_pem=body.get("csr_pem"),
                renew_proof=body.get("renew_proof"),
                signature=body.get("signature"),
                timestamp=body.get("timestamp"),
                expires_at=body.get("expires_at"),
                device_id=body.get("device_id"),
            )
        except MobileEnrollmentError as err:
            raise _http_error(err) from err


    @router.get("/devices")
    def list_mobile_devices(request: Request, user_id: str | None = None) -> dict[str, Any]:
        ctx = _require_auth_ctx(request)
        if _is_admin(ctx):
            devices = manager.list_devices(user_id=user_id)
        else:
            devices = manager.list_devices(user_id=ctx.user_id)
        return {"devices": devices, "count": len(devices)}

    @router.get("/devices/{device_id}")
    def get_mobile_device(request: Request, device_id: str) -> dict[str, Any]:
        ctx = _require_auth_ctx(request)
        try:
            device = manager.get_device(device_id)
        except MobileEnrollmentError as err:
            raise _http_error(err) from err
        if not _is_admin(ctx) and device.user_id != ctx.user_id:
            raise HTTPException(status_code=403, detail={"code": "forbidden", "message": "Access denied"})
        return {"device": device.to_dict()}

    @router.delete("/devices/{device_id}")
    def revoke_mobile_device(request: Request, device_id: str) -> dict[str, Any]:
        ctx = _require_auth_ctx(request)
        try:
            device = manager.get_device(device_id)
        except MobileEnrollmentError as err:
            raise _http_error(err) from err
        if not _is_admin(ctx) and device.user_id != ctx.user_id:
            raise HTTPException(status_code=403, detail={"code": "forbidden", "message": "Access denied"})
        try:
            return manager.revoke_device(device_id)
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    @nodes_router.post("/onboard")
    async def onboard_node(request: Request) -> dict[str, Any]:
        raw_bytes = await request.body()
        raw_text = raw_bytes.decode("utf-8", errors="replace").strip() if raw_bytes else ""
        if not raw_text:
            raise HTTPException(
                status_code=400,
                detail={"code": "invalid_payload", "message": "request body is required"},
            )

        body: dict[str, Any] = {}
        if raw_text.lower().startswith("ozma-node-enroll://"):
            body = {"payload": raw_text}
        else:
            try:
                parsed = json.loads(raw_text)
            except ValueError as exc:
                raise HTTPException(
                    status_code=400,
                    detail={"code": "invalid_payload", "message": f"invalid JSON or node URI: {exc}"},
                ) from exc
            if isinstance(parsed, str):
                body = {"payload": parsed}
            elif isinstance(parsed, dict):
                body = parsed
            else:
                raise HTTPException(
                    status_code=400,
                    detail={"code": "invalid_payload", "message": "request body must be a JSON object or URI"},
                )

        try:
            return manager.onboard_node(
                payload=body.get("payload"),
                token=body.get("token"),
                node_id=body.get("node_id") or body.get("name"),
                machine_class=body.get("machine_class") or body.get("hardware_target") or body.get("target"),
                endpoint=body.get("endpoint"),
            )
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    @nodes_router.post("/register-phone")
    def register_phone_node(request: Request, body: dict[str, Any] = Body(...)) -> dict[str, Any]:
        _require_auth_ctx(request)
        try:
            return manager.register_phone_node(
                device_id=str(body.get("device_id") or body.get("id") or body.get("node_id") or ""),
                mesh_ip=str(body.get("mesh_ip") or ""),
                capabilities=body.get("capabilities"),
                ports=body.get("ports"),
                connection=str(body.get("connection") or "wireguard"),
                vendor=str(body.get("vendor") or "Android"),
            )
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    @nodes_router.post("/{node_id}/phone-audio")
    def post_phone_audio(
        request: Request,
        node_id: str,
        body: dict[str, Any] = Body(...),
    ) -> dict[str, Any]:
        _require_auth_ctx(request)
        try:
            return manager.ingest_phone_audio(
                node_id,
                sample_rate_hz=body.get("sample_rate_hz"),
                channels=body.get("channels"),
                pcm_base64=body.get("pcm_base64"),
                seq=body.get("seq"),
            )
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    @nodes_router.get("/{node_id}/phone-status")
    def get_phone_status(request: Request, node_id: str) -> dict[str, Any]:
        _require_auth_ctx(request)
        try:
            return manager.get_phone_status(node_id)
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    @nodes_router.post("/{node_id}/phone-video")
    def post_phone_video(
        request: Request,
        node_id: str,
        body: dict[str, Any] = Body(...),
    ) -> dict[str, Any]:
        _require_auth_ctx(request)
        try:
            return manager.ingest_phone_video(
                node_id,
                width=body.get("width"),
                height=body.get("height"),
                codec=body.get("codec"),
                frame_base64=body.get("frame_base64"),
                seq=body.get("seq"),
            )
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    @nodes_router.get("/{node_id}/phone-video/latest")
    def get_phone_video_latest(request: Request, node_id: str) -> Response:
        _require_auth_ctx(request)
        try:
            frame_bytes, media_type = manager.get_phone_video_latest(node_id)
        except MobileEnrollmentError as err:
            raise _http_error(err) from err
        return Response(content=frame_bytes, media_type=media_type)

    @nodes_router.post("/{node_id}/phone-audio-downlink")
    def post_phone_audio_downlink(
        request: Request,
        node_id: str,
        body: dict[str, Any] = Body(...),
    ) -> dict[str, Any]:
        _require_auth_ctx(request)
        try:
            return manager.ingest_phone_audio_downlink(
                node_id,
                sample_rate_hz=body.get("sample_rate_hz"),
                channels=body.get("channels"),
                pcm_base64=body.get("pcm_base64"),
                seq=body.get("seq"),
            )
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    @nodes_router.get("/{node_id}/phone-audio-downlink/latest")
    def get_phone_audio_downlink_latest(request: Request, node_id: str) -> Response:
        _require_auth_ctx(request)
        try:
            pcm_bytes, media_type, headers = manager.get_phone_audio_downlink_latest(node_id)
        except MobileEnrollmentError as err:
            raise _http_error(err) from err
        return Response(content=pcm_bytes, media_type=media_type, headers=headers)

    @nodes_router.post("/{node_id}/phone-video-downlink")
    def post_phone_video_downlink(
        request: Request,
        node_id: str,
        body: dict[str, Any] = Body(...),
    ) -> dict[str, Any]:
        _require_auth_ctx(request)
        try:
            return manager.ingest_phone_video_downlink(
                node_id,
                width=body.get("width"),
                height=body.get("height"),
                codec=body.get("codec"),
                frame_base64=body.get("frame_base64"),
                seq=body.get("seq"),
            )
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    @nodes_router.get("/{node_id}/phone-video-downlink/latest")
    def get_phone_video_downlink_latest(request: Request, node_id: str) -> Response:
        _require_auth_ctx(request)
        try:
            frame_bytes, media_type = manager.get_phone_video_downlink_latest(node_id)
        except MobileEnrollmentError as err:
            raise _http_error(err) from err
        return Response(content=frame_bytes, media_type=media_type)

    def _list_pending_approvals(request: Request) -> dict[str, Any]:
        _require_auth_ctx(request)
        pending = manager.list_pending_agent_approvals()
        return {"approvals": pending, "pending": pending, "count": len(pending)}

    def _decide_approval(request: Request, approval_id: str, decision: str) -> dict[str, Any]:
        ctx = _require_auth_ctx(request)
        try:
            return manager.decide_agent_approval(approval_id, decision, decided_by=ctx.user_id)
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    @agent_router.get("/status")
    def get_agent_status(request: Request) -> dict[str, Any]:
        _require_auth_ctx(request)
        return manager.get_agent_status()

    @agent_router.get("/approvals/pending")
    def list_agent_pending_approvals(request: Request) -> dict[str, Any]:
        return _list_pending_approvals(request)

    @agent_router.post("/approvals", status_code=201)
    def enqueue_agent_approval_route(request: Request, body: dict[str, Any] = Body(...)) -> dict[str, Any]:
        _require_auth_ctx(request)
        try:
            approval = manager.enqueue_agent_approval(
                str(body.get("action_summary") or ""),
                agent_name=str(body.get("agent_name") or "ozma-agent"),
                workstation=str(body.get("workstation") or ""),
                approval_id=body.get("approval_id"),
                action_type=str(body.get("action_type") or ""),
            )
            return {"ok": True, "approval": approval}
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    @agent_router.post("/approvals/{approval_id}/approve")
    def approve_agent_action(request: Request, approval_id: str) -> dict[str, Any]:
        return _decide_approval(request, approval_id, "approve")

    @agent_router.post("/approvals/{approval_id}/deny")
    def deny_agent_action(request: Request, approval_id: str) -> dict[str, Any]:
        return _decide_approval(request, approval_id, "deny")

    @agent_router.post("/approvals/{approval_id}/always-allow")
    def always_allow_agent_action(request: Request, approval_id: str) -> dict[str, Any]:
        return _decide_approval(request, approval_id, "always_allow")

    @agent_router.post("/pause")
    def pause_agent(request: Request, body: dict[str, Any] | None = Body(default=None)) -> dict[str, Any]:
        ctx = _require_auth_ctx(request)
        paused = bool(body["paused"]) if isinstance(body, dict) and "paused" in body else True
        return manager.set_agent_paused(paused, actor=ctx.user_id)

    @agent_router.post("/resume")
    def resume_agent(request: Request) -> dict[str, Any]:
        ctx = _require_auth_ctx(request)
        return manager.set_agent_paused(False, actor=ctx.user_id)

    @approvals_router.get("/pending")
    def list_fleet_pending_approvals(request: Request) -> dict[str, Any]:
        return _list_pending_approvals(request)

    @approvals_router.post("/{approval_id}/decide")
    def decide_fleet_approval(
        request: Request,
        approval_id: str,
        body: dict[str, Any] = Body(...),
    ) -> dict[str, Any]:
        return _decide_approval(request, approval_id, str(body.get("decision") or ""))

    @nodes_router.get("/{node_id}/display-ir")
    def get_node_display_ir(request: Request, node_id: str) -> dict[str, Any]:
        _require_auth_ctx(request)
        try:
            return manager.build_node_display_ir(node_id)
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    @display_router.get("/ir")
    def get_fleet_display_ir(request: Request) -> dict[str, Any]:
        _require_auth_ctx(request)
        return manager.build_fleet_display_ir()

    @display_router.post("/ir/action")
    def post_display_ir_action(request: Request, body: dict[str, Any] = Body(...)) -> dict[str, Any]:
        ctx = _require_auth_ctx(request)
        try:
            return manager.record_display_ir_action(
                action_id=str(body.get("action_id") or ""),
                node_id=str(body.get("node_id") or ""),
                actor=ctx.user_id,
            )
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    root.include_router(router)
    root.include_router(nodes_router)
    root.include_router(agent_router)
    root.include_router(approvals_router)
    root.include_router(display_router)
    return root
