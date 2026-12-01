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
import ipaddress
import logging
import secrets
import threading
import time
import uuid
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from typing import Any, Callable
from urllib.parse import unquote

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID
from fastapi import APIRouter, Body, HTTPException, Request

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


def _evaluate_attestation(
    *,
    platform: str,
    key_backing_tier: str,
    key_attestation: Any,
    play_integrity_verdict: Any,
) -> tuple[str, list[str]]:
    """Evaluate Android Key Attestation / Play Integrity or iOS App Attest inputs.

    Returns ``(verdict, reasons)`` where ``verdict`` is one of
    ``"verified"``, ``"unverified"``, or ``"failed"``.
    """
    reasons: list[str] = []
    tier = (key_backing_tier or "software").strip().lower()
    if tier not in VALID_KEY_BACKING_TIERS:
        raise MobileEnrollmentError(
            "invalid_key_backing_tier",
            f"unsupported key_backing_tier: {key_backing_tier}",
            400,
        )

    integrity_passed = True
    if isinstance(play_integrity_verdict, dict):
        if play_integrity_verdict.get("passed") is False:
            integrity_passed = False
            reasons.append("play_integrity_failed")
        verdicts = play_integrity_verdict.get("deviceRecognitionVerdict")
        if isinstance(verdicts, list) and verdicts and "MEETS_DEVICE_INTEGRITY" not in verdicts and "MEETS_STRONG_INTEGRITY" not in verdicts:
            integrity_passed = False
            reasons.append("play_integrity_missing_device_integrity")
    elif isinstance(play_integrity_verdict, str):
        norm = play_integrity_verdict.strip().lower()
        if norm in {"failed", "fail", "rejected", "untrusted"}:
            integrity_passed = False
            reasons.append("play_integrity_failed")

    if not integrity_passed:
        return "failed", reasons

    has_attestation = bool(key_attestation)
    if isinstance(key_attestation, dict) and key_attestation.get("verified") is False:
        return "failed", ["key_attestation_failed"]

    if platform == "android":
        if has_attestation and tier in {"strongbox", "tee"}:
            return "verified", reasons
        if not has_attestation:
            reasons.append("missing_key_attestation")
        if tier == "software":
            reasons.append("software_backed_key")
        return "unverified", reasons

    if platform == "ios":
        if has_attestation and tier == "secure_enclave":
            return "verified", reasons
        if not has_attestation:
            reasons.append("missing_app_attest")
        return "unverified", reasons

    return ("verified" if has_attestation else "unverified"), reasons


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


class MobileClientCA:
    """Dedicated P-256 Mobile Client CA for signing mobile mTLS certificates."""

    def __init__(self, common_name: str = "Ozma Mobile Client CA") -> None:
        self._private_key = ec.generate_private_key(ec.SECP256R1())
        now = datetime.now(timezone.utc)
        subject = issuer = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, common_name)])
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
        now_fn: Callable[[], float] | None = None,
        on_add_wg_peer: Callable[[MobileDevice], None] | None = None,
        on_remove_wg_peer: Callable[[MobileDevice], None] | None = None,
        on_drop_sessions: Callable[[str], None] | None = None,
    ) -> None:
        self._lock = threading.Lock()
        self._ca = mobile_ca or MobileClientCA()
        self._controller_endpoint = controller_endpoint
        self._wg_endpoint = wg_endpoint
        self._wg_controller_public_key = wg_controller_public_key or base64.b64encode(b"ozma-ctrl-wg-key-000000000000000").decode("ascii")
        self._wg_allowed_ips = wg_allowed_ips or ["10.200.0.0/16", "10.201.0.0/16", "10.202.0.0/16", "10.203.0.0/16"]
        self._token_ttl_seconds = token_ttl_seconds
        self._cert_lifetime_days = cert_lifetime_days
        self.max_devices_per_user = max_devices_per_user
        self.require_device_integrity = require_device_integrity
        self._now_fn = now_fn or time.time
        self._on_add_wg_peer = on_add_wg_peer
        self._on_remove_wg_peer = on_remove_wg_peer
        self._on_drop_sessions = on_drop_sessions

        self._tokens: dict[str, EnrollmentToken] = {}
        self._devices: dict[str, MobileDevice] = {}
        self._wg_peers: dict[str, dict[str, str]] = {}
        self._active_sessions: dict[str, set[str]] = {}
        self._revoked_serials: set[str] = set()
        self._next_ip_offset = 2  # skip .0.0 (network) and .0.1 (controller gateway)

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
        key_attestation: Any = None,
        play_integrity_verdict: Any = None,
    ) -> dict[str, Any]:
        """Consume QR token and enroll a mobile device with WG peer + 30-day mTLS cert."""
        now = self._now_fn()
        wg_key = _validate_wg_public_key(wg_public_key)
        pub_key = _extract_p256_public_key(
            mtls_public_key_pem=mtls_public_key_pem,
            csr_pem=csr_pem,
        )
        verdict, reasons = _evaluate_attestation(
            platform=(platform or "android").strip().lower(),
            key_backing_tier=key_backing_tier,
            key_attestation=key_attestation,
            play_integrity_verdict=play_integrity_verdict,
        )

        with self._lock:
            tok_rec = self._consume_token_locked(token, now)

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

            dev_id = (device_id or "").strip() or str(uuid.uuid4())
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
                play_integrity_verdict=play_integrity_verdict,
            )
            self._devices[dev_id] = device
            self._wg_peers[dev_id] = {
                "public_key": wg_key,
                "allowed_ips": f"{assigned_ip}/32",
            }
            tok_rec.device_id = dev_id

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

    def authenticate_mtls(self, cert_pem: str) -> MobileDevice:
        """Verify an mTLS client certificate against CA, expiry, and revocation blocklist."""
        if not cert_pem or not cert_pem.strip():
            raise MobileEnrollmentError("mtls_required", "mTLS client certificate is required", 401)
        now_ts = self._now_fn()
        now_dt = datetime.fromtimestamp(now_ts, tz=timezone.utc)
        _, user_id, device_id, serial_hex = self._ca.verify_client_cert(cert_pem, now=now_dt)

        with self._lock:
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

    def renew(
        self,
        *,
        client_cert_pem: str,
        mtls_public_key_pem: str | None = None,
        csr_pem: str | None = None,
    ) -> dict[str, Any]:
        """Issue a fresh 30-day mTLS cert for an mTLS-authenticated mobile device."""
        device = self.authenticate_mtls(client_cert_pem)
        now_ts = self._now_fn()
        now_dt = datetime.fromtimestamp(now_ts, tz=timezone.utc)

        if mtls_public_key_pem or csr_pem:
            pub_key = _extract_p256_public_key(
                mtls_public_key_pem=mtls_public_key_pem,
                csr_pem=csr_pem,
            )
        else:
            pub_key = _extract_p256_public_key(mtls_public_key_pem=device.mtls_public_key_pem)

        with self._lock:
            if device.revoked:
                raise MobileEnrollmentError("device_revoked", "mobile device has been revoked", 401)
            old_serial = device.cert_serial
            cert_pem, new_serial, expires_dt = self._ca.issue_client_cert(
                user_id=device.user_id,
                device_id=device.device_id,
                public_key=pub_key,
                lifetime_days=self._cert_lifetime_days,
                now=now_dt,
            )
            self._revoked_serials.add(old_serial)
            device.cert_serial = new_serial
            device.expires_at = expires_dt.timestamp()
            device.last_seen = now_ts
            device.mtls_public_key_pem = pub_key.public_bytes(
                serialization.Encoding.PEM,
                serialization.PublicFormat.SubjectPublicKeyInfo,
            ).decode("ascii")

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


def _extract_client_cert_pem(request: Request) -> str:
    """Extract mTLS client certificate PEM from ASGI TLS extension or proxy header."""
    tls_ext = request.scope.get("extensions", {}).get("tls", {})
    if isinstance(tls_ext, dict) and tls_ext.get("client_cert"):
        return str(tls_ext["client_cert"])
    state_cert = getattr(request.state, "mtls_cert_pem", None)
    if state_cert:
        return str(state_cert)
    for header in ("x-client-cert", "x-ssl-client-cert"):
        raw = request.headers.get(header)
        if raw:
            decoded = unquote(raw)
            if "BEGIN CERTIFICATE" in decoded:
                return decoded
            try:
                return base64.b64decode(raw, validate=True).decode("utf-8")
            except Exception:
                return decoded
    return ""


def _require_auth_ctx(request: Request) -> AuthContext:
    ctx = getattr(request.state, "auth", None)
    if ctx is None or not getattr(ctx, "authenticated", False):
        raise HTTPException(status_code=401, detail={"code": "unauthenticated", "message": "Authentication required"})
    return ctx


def _is_admin(ctx: AuthContext) -> bool:
    return SCOPE_ADMIN in (ctx.scopes or []) or ctx.auth_method == "none"


def build_router(manager: MobileEnrollmentManager) -> APIRouter:
    """Build the `/api/v1/mobile/*` FastAPI router."""
    router = APIRouter(prefix="/api/v1/mobile", tags=["mobile"])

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
                key_attestation=body.get("key_attestation"),
                play_integrity_verdict=body.get("play_integrity_verdict"),
            )
        except MobileEnrollmentError as err:
            raise _http_error(err) from err

    @router.post("/renew")
    def renew_mobile_cert(request: Request, body: dict[str, Any] = Body(default={})) -> dict[str, Any]:
        cert_pem = _extract_client_cert_pem(request)
        try:
            return manager.renew(
                client_cert_pem=cert_pem,
                mtls_public_key_pem=body.get("mtls_public_key_pem"),
                csr_pem=body.get("csr_pem"),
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

    return router
