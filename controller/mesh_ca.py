# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Controller-issued X.509 mesh CA for QUIC tunnel identities.

The QUIC mesh gives every node a TLS 1.3 identity whose CN/SAN is the Ozma node
id. Without a CA, peers pin the leaf certificate SHA-256 and any rotation breaks
the pin. This module makes the controller the trust root instead:

* a 10-year ECDSA P-256 CA certificate/key pair is created on first use;
* nodes submit a PKCS#10 CSR whose CN/SAN is their node id;
* the controller validates the CSR and signs a 90-day node certificate;
* nodes persist the leaf and the CA chain and trust peers by CA, never pin.

The CA private key is written ``0600`` inside a ``0700`` directory and is never
serialized, returned by an endpoint, or logged. The public CA certificate and its
SHA-256 fingerprint are the only values that leave the controller.

Disable the CA with ``OZMA_MESH_CA_ENABLED=0``; without a configured
``OZMA_MESH_CA_DIR`` the CA defaults to off, so an unconfigured controller keeps
the self-signed pinning mode.
"""

from __future__ import annotations

import datetime as _dt
import hashlib
import json
import os
import re
import threading
from dataclasses import dataclass
from pathlib import Path

from cryptography import x509
from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

from mesh_revocations import (
    DEFAULT_FEED_TTL_SECONDS,
    MAX_FEED_TTL_SECONDS,
    MeshRevocationError,
    RevocationEntry,
    build_feed,
    canonical_revocation_body,
    parse_timestamp,
    signature_entry,
)

DEFAULT_CA_DIR = Path(__file__).resolve().parent / "mesh_ca"
CA_CERT_FILE = "mesh-ca.cert.pem"
CA_KEY_FILE = "mesh-ca.key.pem"
# Staging pair used to install a new CA without ever leaving a mismatched or
# missing key/cert pair after a crash. Recovery completes the install on the
# next start.
NEXT_CA_CERT_FILE = "mesh-ca.next.cert.pem"
NEXT_CA_KEY_FILE = "mesh-ca.next.key.pem"
# Previous CA certificate kept during a rotation overlap. The private key is
# retained only while an overlap is active so revocation feeds can be signed by
# both CAs; it is deleted when the overlap ends.
PREVIOUS_CA_CERT_FILE = "mesh-ca.previous.cert.pem"
PREVIOUS_CA_KEY_FILE = "mesh-ca.previous.key.pem"
ROTATION_STATE_FILE = "mesh-ca.rotation.json"
DEFAULT_CA_VALIDITY_DAYS = 3650  # ten years
DEFAULT_NODE_VALIDITY_DAYS = 90
MAX_NODE_VALIDITY_DAYS = 365
MAX_CSR_BYTES = 64 * 1024
CLOCK_SKEW = _dt.timedelta(minutes=5)
CA_COMMON_NAME = "Ozma Mesh CA"
CA_ORGANISATION = "Ozma"
MAX_NODE_ID_LENGTH = 63
_NODE_ID_PATTERN = re.compile(r"^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$")


class MeshCaError(ValueError):
    """Typed mesh CA configuration or issuance failure.

    ``code`` is a stable machine-readable value; the message never contains key
    material or CSR contents.
    """

    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code


@dataclass(frozen=True)
class IssuedMeshCertificate:
    """One signed node certificate and its trust chain."""

    node_id: str
    certificate_pem: str
    chain_pem: str
    expires_at: _dt.datetime
    ca_fingerprint: str
    serial_number: int
    certificate_fingerprint: str
    ca_not_after: _dt.datetime
    previous_ca_not_after: _dt.datetime | None = None

    def to_dict(self) -> dict[str, str]:
        body = {
            "mesh_ca_certificate": self.certificate_pem,
            "mesh_ca_chain": self.chain_pem,
            "mesh_ca_expires_at": _format_timestamp(self.expires_at),
            "mesh_ca_fingerprint": self.ca_fingerprint,
            "mesh_ca_not_after": _format_timestamp(self.ca_not_after),
        }
        if self.previous_ca_not_after is not None:
            body["previous_ca_not_after"] = _format_timestamp(
                self.previous_ca_not_after
            )
        return body


@dataclass(frozen=True)
class CsrIdentity:
    """Validated CSR node id and public-key fingerprint (SPKI SHA-256)."""

    node_id: str
    public_key_fingerprint: str


@dataclass(frozen=True)
class MeshCaStatus:
    """Public, key-free CA status for node prefetch and rotation checks."""

    ca_fingerprint: str
    certificate_pem: str
    expires_at: _dt.datetime
    chain_pem: str = ""
    previous_ca_fingerprint: str | None = None
    previous_ca_not_after: _dt.datetime | None = None

    def to_dict(self) -> dict[str, str]:
        body = {
            "mesh_ca_fingerprint": self.ca_fingerprint,
            "mesh_ca_certificate": self.certificate_pem,
            "mesh_ca_expires_at": _format_timestamp(self.expires_at),
            "mesh_ca_chain": self.chain_pem or self.certificate_pem,
            "mesh_ca_not_after": _format_timestamp(self.expires_at),
        }
        if self.previous_ca_fingerprint is not None:
            body["mesh_ca_previous_fingerprint"] = self.previous_ca_fingerprint
        if self.previous_ca_not_after is not None:
            body["previous_ca_not_after"] = _format_timestamp(
                self.previous_ca_not_after
            )
        return body


class MeshCaIssuer:
    """A loaded X.509 mesh CA that signs node CSRs."""

    def __init__(
        self,
        directory: str | os.PathLike[str] | None = None,
        validity_days: int = DEFAULT_NODE_VALIDITY_DAYS,
    ) -> None:
        self._directory = Path(directory).expanduser() if directory else DEFAULT_CA_DIR
        if not isinstance(validity_days, int) or not 0 < validity_days <= MAX_NODE_VALIDITY_DAYS:
            raise MeshCaError(
                "mesh_ca_validity_invalid",
                f"mesh CA node validity must be between 1 and {MAX_NODE_VALIDITY_DAYS} days",
            )
        self.validity_days = validity_days
        self._lock = threading.RLock()
        self._certificate: x509.Certificate | None = None
        self._key: ec.EllipticCurvePrivateKey | None = None
        self._fingerprint: str | None = None
        self._previous_certificate: x509.Certificate | None = None
        self._previous_key: ec.EllipticCurvePrivateKey | None = None
        self._overlap_until: _dt.datetime | None = None
        self._rotation_loaded = False

    # ── configuration ───────────────────────────────────────────────────────

    @classmethod
    def from_settings(
        cls,
        directory: str,
        validity_days: int = DEFAULT_NODE_VALIDITY_DAYS,
        enabled: bool = False,
    ) -> "MeshCaIssuer | None":
        """Build and load an issuer, or ``None`` when the CA is disabled.

        ``enabled`` is normally ``OZMA_MESH_CA_ENABLED``; an unset variable is
        resolved by ``Config`` to "configured directory means enabled".
        """
        if not enabled:
            return None
        issuer = cls(directory.strip() or None, validity_days)
        issuer.initialise()
        return issuer

    @property
    def directory(self) -> Path:
        return self._directory

    def initialise(self) -> None:
        """Load the CA pair, creating it atomically on first use."""
        with self._lock:
            if self._certificate is not None:
                return
            directory = self._directory
            try:
                directory.mkdir(parents=True, exist_ok=True, mode=0o700)
                os.chmod(directory, 0o700)
            except OSError as error:
                raise MeshCaError(
                    "mesh_ca_io", f"create mesh CA directory {directory}: {error}"
                ) from error

            certificate_path = directory / CA_CERT_FILE
            key_path = directory / CA_KEY_FILE
            # A crash during a previous install/rotation leaves a staged pair.
            # Completing it first keeps the CA usable and the pair consistent.
            self._recover_staged_pair()
            certificate_present = certificate_path.is_file()
            key_present = key_path.is_file()
            if certificate_present != key_present:
                raise MeshCaError(
                    "mesh_ca_incomplete",
                    f"mesh CA in {directory} must contain both {CA_CERT_FILE} and {CA_KEY_FILE}",
                )

            if certificate_present and key_present:
                self._load(certificate_path, key_path)
            else:
                self._create()
            self._load_rotation_state()

    # ── public properties ───────────────────────────────────────────────────

    @property
    def fingerprint(self) -> str:
        """Lowercase hex SHA-256 of the DER CA certificate."""
        self._ensure()
        assert self._fingerprint is not None
        return self._fingerprint

    def certificate_pem(self) -> str:
        self._ensure()
        assert self._certificate is not None
        return _pem(self._certificate)

    def status(self) -> MeshCaStatus:
        self._ensure()
        assert self._certificate is not None
        previous = self._previous_certificate if self._overlap_active() else None
        return MeshCaStatus(
            ca_fingerprint=self.fingerprint,
            certificate_pem=self.certificate_pem(),
            expires_at=self._certificate.not_valid_after_utc,
            chain_pem=self.chain_pem(),
            previous_ca_fingerprint=_fingerprint(previous) if previous else None,
            previous_ca_not_after=self._overlap_until if previous else None,
        )

    def chain_pem(self) -> str:
        """Current CA PEM, plus the previous CA during an active overlap."""
        self._ensure()
        parts = [self.certificate_pem()]
        previous = self._previous_certificate
        if previous is not None and self._overlap_active():
            parts.append(_pem(previous))
        return "".join(parts)

    def previous_certificate_pem(self) -> str | None:
        self._ensure()
        if self._previous_certificate is None:
            return None
        return _pem(self._previous_certificate)

    @property
    def previous_fingerprint(self) -> str | None:
        self._ensure()
        if self._previous_certificate is None:
            return None
        return _fingerprint(self._previous_certificate)

    @property
    def overlap_until(self) -> _dt.datetime | None:
        self._ensure()
        return self._overlap_until if self._overlap_active() else None

    def _overlap_active(self) -> bool:
        return (
            self._overlap_until is not None
            and self._overlap_until > _dt.datetime.now(_dt.timezone.utc)
        )

    # ── rotation ────────────────────────────────────────────────────────────

    def rotate(self, overlap_seconds: int = 7 * 24 * 60 * 60) -> MeshCaStatus:
        """Replace the current CA, keeping the old certificate for ``overlap_seconds``.

        New leaves are signed by the new key. The new pair is staged and flushed
        before the previous state is archived and the staged pair is installed,
        so a crash at any point either keeps the old CA usable or is completed
        from staging on the next start. The previous private key is retained
        only for the overlap window so revocation feeds can be dual-signed; it
        is deleted when the overlap ends.
        """
        self._ensure()
        if not isinstance(overlap_seconds, int) or not 0 <= overlap_seconds <= 365 * 24 * 60 * 60:
            raise MeshCaError(
                "mesh_ca_overlap_invalid",
                "mesh CA overlap must be between 0 and 365 days",
            )
        with self._lock:
            assert self._certificate is not None and self._key is not None
            previous = self._certificate
            previous_key = self._key
            new_certificate, new_key = _generate_ca_pair()
            now = _dt.datetime.now(_dt.timezone.utc)
            overlap_until = (
                now + _dt.timedelta(seconds=overlap_seconds)
                if overlap_seconds > 0
                else now
            )
            # Stage the new pair first. The current CA stays untouched and
            # usable until the staged pair and archived previous state are
            # durable.
            self._stage_pair(new_certificate, new_key)
            self._write_rotation_state(
                previous,
                overlap_until,
                previous_key=previous_key if overlap_seconds > 0 else None,
            )
            self._install_staged_pair()
            self._certificate = new_certificate
            self._key = new_key
            self._fingerprint = _fingerprint(new_certificate)
            self._previous_certificate = previous
            self._previous_key = previous_key if overlap_seconds > 0 else None
            self._overlap_until = overlap_until
            if self._previous_key is None:
                self._remove_previous_key()
            return MeshCaStatus(
                ca_fingerprint=self.fingerprint,
                certificate_pem=self.certificate_pem(),
                expires_at=self._certificate.not_valid_after_utc,
                chain_pem=self.chain_pem(),
                previous_ca_fingerprint=_fingerprint(previous),
                previous_ca_not_after=(
                    self._overlap_until if self._overlap_active() else None
                ),
            )

    def set_overlap(self, overlap_seconds: int) -> MeshCaStatus:
        """Set (or clear with ``0``) the previous-CA overlap deadline."""
        self._ensure()
        if not isinstance(overlap_seconds, int) or not 0 <= overlap_seconds <= 365 * 24 * 60 * 60:
            raise MeshCaError(
                "mesh_ca_overlap_invalid",
                "mesh CA overlap must be between 0 and 365 days",
            )
        with self._lock:
            if self._previous_certificate is None:
                raise MeshCaError(
                    "mesh_ca_no_previous",
                    "mesh CA has no previous certificate to keep during an overlap",
                )
            self._overlap_until = (
                _dt.datetime.now(_dt.timezone.utc) + _dt.timedelta(seconds=overlap_seconds)
                if overlap_seconds > 0
                else _dt.datetime.now(_dt.timezone.utc)
            )
            if overlap_seconds == 0:
                self._previous_key = None
                self._remove_previous_key()
            self._write_rotation_state(self._previous_certificate, self._overlap_until)
            assert self._certificate is not None
            return MeshCaStatus(
                ca_fingerprint=self.fingerprint,
                certificate_pem=self.certificate_pem(),
                expires_at=self._certificate.not_valid_after_utc,
                chain_pem=self.chain_pem(),
                previous_ca_fingerprint=_fingerprint(self._previous_certificate),
                previous_ca_not_after=(
                    self._overlap_until if self._overlap_active() else None
                ),
            )

    def clear_overlap(self) -> MeshCaStatus:
        return self.set_overlap(0)

    # ── revocation feed ─────────────────────────────────────────────────────

    def sign_revocation_feed(
        self,
        entries: list[RevocationEntry],
        *,
        ttl_seconds: int = DEFAULT_FEED_TTL_SECONDS,
        now: _dt.datetime | None = None,
    ) -> dict:
        """Sign the canonical revocation body with the mesh CA key.

        The signature is ECDSA P-256/SHA-256 over the compact canonical JSON
        body carried in ``signed_payload``. Nodes verify it with the CA
        certificate they already trust; the feed itself is transport-agnostic.
        """
        self._ensure()
        assert self._key is not None
        if not isinstance(ttl_seconds, int) or not 0 < ttl_seconds <= MAX_FEED_TTL_SECONDS:
            raise MeshRevocationError(
                "mesh_revocation_feed_ttl_invalid",
                f"revocation feed TTL must be between 1 and {MAX_FEED_TTL_SECONDS} seconds",
            )
        issued_at = (now or _dt.datetime.now(_dt.timezone.utc)).astimezone(
            _dt.timezone.utc
        ).replace(microsecond=0)
        expires_at = issued_at + _dt.timedelta(seconds=ttl_seconds)
        feed_entries = [entry.to_feed_dict() for entry in entries]
        with self._lock:
            assert self._key is not None
            payload = canonical_revocation_body(
                issued_at=_format_timestamp(issued_at),
                expires_at=_format_timestamp(expires_at),
                key_id=self.fingerprint,
                entries=feed_entries,
            )
            signature = self._key.sign(payload, ec.ECDSA(hashes.SHA256()))
            signatures = [
                signature_entry(
                    issued_at=_format_timestamp(issued_at),
                    expires_at=_format_timestamp(expires_at),
                    key_id=self.fingerprint,
                    entries=feed_entries,
                    signature=signature,
                )
            ]
            previous_key = self._previous_key
            previous = self._previous_certificate
            if (
                previous_key is not None
                and previous is not None
                and self._overlap_active()
            ):
                previous_key_id = _fingerprint(previous)
                previous_payload = canonical_revocation_body(
                    issued_at=_format_timestamp(issued_at),
                    expires_at=_format_timestamp(expires_at),
                    key_id=previous_key_id,
                    entries=feed_entries,
                )
                previous_signature = previous_key.sign(
                    previous_payload, ec.ECDSA(hashes.SHA256())
                )
                signatures.append(
                    signature_entry(
                        issued_at=_format_timestamp(issued_at),
                        expires_at=_format_timestamp(expires_at),
                        key_id=previous_key_id,
                        entries=feed_entries,
                        signature=previous_signature,
                    )
                )
            feed = build_feed(
                issued_at=issued_at,
                expires_at=expires_at,
                key_id=self.fingerprint,
                entries=entries,
                signature=signature,
            )
        if len(signatures) > 1:
            feed["signatures"] = signatures
        return feed

    # ── issuance ────────────────────────────────────────────────────────────

    def sign_csr(
        self,
        csr_pem: str,
        node_id: str,
        validity_days: int | None = None,
    ) -> IssuedMeshCertificate:
        """Validate and sign a node CSR.

        The CSR signature, CN and DNS SAN must all identify ``node_id``. A
        malformed CSR, a foreign node id, an expired request or a CSR with
        extra SANs is a typed :class:`MeshCaError` and no certificate is
        produced.
        """
        self._ensure()
        node_id = _validate_node_id(node_id)
        days = validity_days if validity_days is not None else self.validity_days
        if not isinstance(days, int) or not 0 < days <= MAX_NODE_VALIDITY_DAYS:
            raise MeshCaError(
                "mesh_ca_validity_invalid",
                f"mesh CA node validity must be between 1 and {MAX_NODE_VALIDITY_DAYS} days",
            )

        csr = _load_csr(csr_pem)
        _verify_csr_node(csr, node_id)

        assert self._certificate is not None and self._key is not None
        now = _dt.datetime.now(_dt.timezone.utc).replace(microsecond=0)
        not_after = now + _dt.timedelta(days=days)
        builder = (
            x509.CertificateBuilder()
            .subject_name(csr.subject)
            .issuer_name(self._certificate.subject)
            .public_key(csr.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(now - CLOCK_SKEW)
            .not_valid_after(not_after)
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
                x509.ExtendedKeyUsage(
                    [ExtendedKeyUsageOID.SERVER_AUTH, ExtendedKeyUsageOID.CLIENT_AUTH]
                ),
                critical=False,
            )
            .add_extension(
                x509.SubjectKeyIdentifier.from_public_key(csr.public_key()),
                critical=False,
            )
            .add_extension(
                x509.AuthorityKeyIdentifier.from_issuer_public_key(
                    self._certificate.public_key()
                ),
                critical=False,
            )
        )
        try:
            san = csr.extensions.get_extension_for_class(x509.SubjectAlternativeName)
        except x509.ExtensionNotFound:
            san = None
        if san is not None:
            builder = builder.add_extension(san.value, critical=False)

        certificate = builder.sign(self._key, hashes.SHA256())
        return IssuedMeshCertificate(
            node_id=node_id,
            certificate_pem=_pem(certificate),
            chain_pem=self.chain_pem(),
            expires_at=not_after,
            ca_fingerprint=self.fingerprint,
            serial_number=certificate.serial_number,
            certificate_fingerprint=_fingerprint(certificate),
            ca_not_after=self._certificate.not_valid_after_utc,
            previous_ca_not_after=(
                self._overlap_until if self._overlap_active() else None
            ),
        )

    # ── internals ───────────────────────────────────────────────────────────

    def _ensure(self) -> None:
        if self._certificate is None:
            self.initialise()

    def _load_rotation_state(self) -> None:
        if self._rotation_loaded:
            return
        self._rotation_loaded = True
        state_path = self._directory / ROTATION_STATE_FILE
        previous_path = self._directory / PREVIOUS_CA_CERT_FILE
        if not state_path.is_file() or not previous_path.is_file():
            return
        try:
            state = json.loads(state_path.read_text())
            previous = x509.load_pem_x509_certificate(previous_path.read_bytes())
        except (OSError, ValueError, TypeError) as error:
            raise MeshCaError(
                "mesh_ca_invalid", "mesh CA rotation state is not valid"
            ) from error
        if not isinstance(state, dict):
            raise MeshCaError("mesh_ca_invalid", "mesh CA rotation state is not an object")
        overlap_until = state.get("overlap_until")
        try:
            parsed_overlap = parse_timestamp(str(overlap_until)) if overlap_until else None
        except MeshRevocationError as error:
            raise MeshCaError("mesh_ca_invalid", str(error)) from error
        self._previous_certificate = previous
        self._overlap_until = parsed_overlap
        previous_key_path = self._directory / PREVIOUS_CA_KEY_FILE
        if previous_key_path.is_file():
            try:
                previous_key = serialization.load_pem_private_key(
                    previous_key_path.read_bytes(), password=None
                )
            except (OSError, ValueError, TypeError) as error:
                raise MeshCaError(
                    "mesh_ca_invalid", "mesh CA previous private key is not valid PEM"
                ) from error
            if (
                not isinstance(previous_key, ec.EllipticCurvePrivateKey)
                or previous_key.public_key().public_numbers()
                != previous.public_key().public_numbers()
            ):
                raise MeshCaError(
                    "mesh_ca_invalid",
                    "mesh CA previous private key does not match the previous certificate",
                )
            if self._overlap_active():
                self._previous_key = previous_key
            else:
                self._remove_previous_key()

    def _write_rotation_state(
        self,
        previous: x509.Certificate | None,
        overlap_until: _dt.datetime | None,
        *,
        previous_key: ec.EllipticCurvePrivateKey | None = None,
    ) -> None:
        previous_path = self._directory / PREVIOUS_CA_CERT_FILE
        state_path = self._directory / ROTATION_STATE_FILE
        try:
            self._directory.mkdir(parents=True, exist_ok=True, mode=0o700)
            if previous is not None:
                _write_private(previous_path, _pem(previous).encode("ascii"))
                if previous_key is not None:
                    _write_private(
                        self._directory / PREVIOUS_CA_KEY_FILE,
                        _serialize_key(previous_key),
                    )
                state = {
                    "previous_fingerprint": _fingerprint(previous),
                    "previous_not_after": _format_timestamp(
                        previous.not_valid_after_utc
                    ),
                    "overlap_until": (
                        _format_timestamp(overlap_until) if overlap_until else None
                    ),
                    "previous_key_present": (
                        previous_key is not None
                        or (self._directory / PREVIOUS_CA_KEY_FILE).is_file()
                    ),
                }
            else:
                previous_path.unlink(missing_ok=True)
                _unlink_quietly(self._directory / PREVIOUS_CA_KEY_FILE)
                state = {
                    "previous_fingerprint": None,
                    "overlap_until": None,
                    "previous_key_present": False,
                }
            _write_private(
                state_path,
                json.dumps(state, sort_keys=True).encode("utf-8"),
            )
            _fsync_directory(self._directory)
        except OSError as error:
            raise MeshCaError(
                "mesh_ca_io", f"write mesh CA rotation state: {error}"
            ) from error

    def _remove_previous_key(self) -> None:
        try:
            _unlink_quietly(self._directory / PREVIOUS_CA_KEY_FILE)
        except OSError:
            pass

    def _stage_pair(
        self, certificate: x509.Certificate, key: ec.EllipticCurvePrivateKey
    ) -> None:
        """Write the new pair to staging files and flush them to disk."""
        try:
            self._directory.mkdir(parents=True, exist_ok=True, mode=0o700)
            _write_private(
                self._directory / NEXT_CA_CERT_FILE,
                _pem(certificate).encode("ascii"),
            )
            _write_private(
                self._directory / NEXT_CA_KEY_FILE,
                _serialize_key(key),
            )
            _fsync_directory(self._directory)
        except OSError as error:
            raise MeshCaError("mesh_ca_io", f"stage mesh CA pair: {error}") from error

    def _install_staged_pair(self) -> None:
        """Install the staged pair over the current one.

        The staged pair is kept until both files have been replaced, so a crash
        between the two writes is completed by :meth:`_recover_staged_pair` on
        the next start.
        """
        staged_certificate = self._directory / NEXT_CA_CERT_FILE
        staged_key = self._directory / NEXT_CA_KEY_FILE
        try:
            certificate_bytes = staged_certificate.read_bytes()
            key_bytes = staged_key.read_bytes()
            _write_private(self._directory / CA_CERT_FILE, certificate_bytes)
            _write_private(self._directory / CA_KEY_FILE, key_bytes)
            _unlink_quietly(staged_certificate)
            _unlink_quietly(staged_key)
            _fsync_directory(self._directory)
        except OSError as error:
            raise MeshCaError("mesh_ca_io", f"install mesh CA pair: {error}") from error

    def _recover_staged_pair(self) -> None:
        staged_certificate = self._directory / NEXT_CA_CERT_FILE
        staged_key = self._directory / NEXT_CA_KEY_FILE
        certificate_present = staged_certificate.is_file()
        key_present = staged_key.is_file()
        if not certificate_present and not key_present:
            return
        if certificate_present != key_present:
            # A crash during staging can leave only one temporary file; the
            # current pair was never touched, so discard the partial staging.
            _unlink_quietly(staged_certificate)
            _unlink_quietly(staged_key)
            return
        # Never install a staged pair that does not validate.
        _read_pair(staged_certificate, staged_key)
        self._install_staged_pair()

    def _load(self, certificate_path: Path, key_path: Path) -> None:
        certificate, key = _read_pair(certificate_path, key_path)
        self._certificate = certificate
        self._key = key
        self._fingerprint = _fingerprint(certificate)

    def _create(self) -> None:
        certificate, key = _generate_ca_pair()
        self._stage_pair(certificate, key)
        self._install_staged_pair()
        self._certificate = certificate
        self._key = key
        self._fingerprint = _fingerprint(certificate)


def validate_node_id(node_id: str) -> str:
    """Validate a mesh node id as a single lowercase DNS label.

    Allowed: ``[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?``. Wildcards, slashes,
    spaces, dots and uppercase are rejected so a node id can never escape the
    CN/SAN or revocation-ledger namespace.
    """
    text = (node_id or "").strip()
    if (
        not text
        or len(text) > MAX_NODE_ID_LENGTH
        or not _NODE_ID_PATTERN.fullmatch(text)
    ):
        raise MeshCaError(
            "mesh_ca_node_id_invalid",
            "mesh node id must be a lowercase DNS label: 1-63 chars, "
            "letters digits and hyphens, no leading/trailing hyphen",
        )
    return text


# Backwards-compatible private alias for existing callers/tests.
_validate_node_id = validate_node_id


def inspect_csr(csr_pem: str, node_id: str) -> CsrIdentity:
    """Validate a CSR signature, CN/SAN and return its key fingerprint.

    This does not sign anything; enrollment uses it to check the token's key
    binding before consuming the one-time token.
    """
    node_id = validate_node_id(node_id)
    csr = _load_csr(csr_pem)
    _verify_csr_node(csr, node_id)
    return CsrIdentity(
        node_id=node_id,
        public_key_fingerprint=_public_key_fingerprint(csr.public_key()),
    )


def csr_public_key_fingerprint(csr_pem: str) -> str:
    """Return the SPKI SHA-256 of a CSR without validating its CN/SAN."""
    return _public_key_fingerprint(_load_csr(csr_pem).public_key())


def _load_csr(csr_pem: str) -> x509.CertificateSigningRequest:
    if not isinstance(csr_pem, str) or not csr_pem.strip():
        raise MeshCaError("mesh_ca_csr_missing", "mesh CA enrollment requires a CSR")
    if len(csr_pem.encode("utf-8")) > MAX_CSR_BYTES:
        raise MeshCaError("mesh_ca_csr_malformed", "mesh CA CSR exceeds the size limit")
    try:
        csr = x509.load_pem_x509_csr(csr_pem.encode("utf-8"))
    except ValueError as error:
        raise MeshCaError("mesh_ca_csr_malformed", "mesh CA CSR is not valid PEM") from error
    try:
        valid = csr.is_signature_valid
    except (InvalidSignature, ValueError) as error:
        raise MeshCaError(
            "mesh_ca_csr_signature_invalid", "mesh CA CSR signature is invalid"
        ) from error
    if not valid:
        raise MeshCaError(
            "mesh_ca_csr_signature_invalid", "mesh CA CSR signature is invalid"
        )
    return csr


def _verify_csr_node(csr: x509.CertificateSigningRequest, node_id: str) -> None:
    common_names = [
        attribute.value
        for attribute in csr.subject.get_attributes_for_oid(NameOID.COMMON_NAME)
    ]
    if common_names != [node_id]:
        raise MeshCaError(
            "mesh_ca_node_mismatch",
            "mesh CA CSR subject CN does not match the registering node id",
        )
    try:
        san = csr.extensions.get_extension_for_class(x509.SubjectAlternativeName)
    except x509.ExtensionNotFound as error:
        raise MeshCaError(
            "mesh_ca_node_mismatch", "mesh CA CSR must contain a DNS SAN"
        ) from error
    general_names = san.value.get_values_for_type(x509.DNSName)
    if general_names != [node_id]:
        raise MeshCaError(
            "mesh_ca_node_mismatch",
            "mesh CA CSR DNS SAN does not match the registering node id",
        )
    all_names = list(san.value)
    if len(all_names) != 1 or not isinstance(all_names[0], x509.DNSName):
        raise MeshCaError(
            "mesh_ca_node_mismatch",
            "mesh CA CSR must contain exactly one DNS SAN",
        )


def _generate_ca_pair() -> tuple[x509.Certificate, ec.EllipticCurvePrivateKey]:
    key = ec.generate_private_key(ec.SECP256R1())
    now = _dt.datetime.now(_dt.timezone.utc)
    subject = x509.Name(
        [
            x509.NameAttribute(NameOID.ORGANIZATION_NAME, CA_ORGANISATION),
            x509.NameAttribute(NameOID.COMMON_NAME, CA_COMMON_NAME),
        ]
    )
    certificate = (
        x509.CertificateBuilder()
        .subject_name(subject)
        .issuer_name(subject)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - CLOCK_SKEW)
        .not_valid_after(now + _dt.timedelta(days=DEFAULT_CA_VALIDITY_DAYS))
        .add_extension(x509.BasicConstraints(ca=True, path_length=None), critical=True)
        .add_extension(
            x509.KeyUsage(
                digital_signature=True,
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
        .add_extension(
            x509.SubjectKeyIdentifier.from_public_key(key.public_key()),
            critical=False,
        )
        .add_extension(
            x509.AuthorityKeyIdentifier.from_issuer_public_key(key.public_key()),
            critical=False,
        )
        .sign(key, hashes.SHA256())
    )
    return certificate, key


def _serialize_key(key: ec.EllipticCurvePrivateKey) -> bytes:
    return key.private_bytes(
        serialization.Encoding.PEM,
        serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption(),
    )


def _read_pair(
    certificate_path: Path, key_path: Path
) -> tuple[x509.Certificate, ec.EllipticCurvePrivateKey]:
    try:
        os.chmod(certificate_path, 0o600)
        os.chmod(key_path, 0o600)
        certificate = x509.load_pem_x509_certificate(certificate_path.read_bytes())
        key = serialization.load_pem_private_key(key_path.read_bytes(), password=None)
    except OSError as error:
        raise MeshCaError("mesh_ca_io", f"read mesh CA pair: {error}") from error
    except (ValueError, TypeError) as error:
        raise MeshCaError("mesh_ca_invalid", "mesh CA pair is not valid PEM") from error
    if not isinstance(key, ec.EllipticCurvePrivateKey):
        raise MeshCaError(
            "mesh_ca_invalid", "mesh CA private key must be an EC P-256 key"
        )
    if not isinstance(certificate.public_key(), ec.EllipticCurvePublicKey) or (
        certificate.public_key().public_numbers() != key.public_key().public_numbers()
    ):
        raise MeshCaError(
            "mesh_ca_invalid", "mesh CA private key does not match the certificate"
        )
    try:
        basic = certificate.extensions.get_extension_for_class(x509.BasicConstraints)
    except x509.ExtensionNotFound as error:
        raise MeshCaError(
            "mesh_ca_invalid", "mesh CA certificate has no CA constraint"
        ) from error
    if not basic.value.ca:
        raise MeshCaError("mesh_ca_invalid", "mesh CA certificate is not a CA")
    return certificate, key


def _public_key_fingerprint(
    public_key: ec.EllipticCurvePublicKey,
) -> str:
    der = public_key.public_bytes(
        serialization.Encoding.DER,
        serialization.PublicFormat.SubjectPublicKeyInfo,
    )
    return hashlib.sha256(der).hexdigest()


def _unlink_quietly(path: Path) -> None:
    try:
        path.unlink(missing_ok=True)
    except OSError:
        pass


def _fsync_directory(directory: Path) -> None:
    """Flush a directory entry after rename so a crash cannot lose the pair."""
    flags = os.O_RDONLY
    if hasattr(os, "O_DIRECTORY"):
        flags |= os.O_DIRECTORY
    descriptor = os.open(directory, flags)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def _fingerprint(certificate: x509.Certificate) -> str:
    return hashlib.sha256(
        certificate.public_bytes(serialization.Encoding.DER)
    ).hexdigest()


def _pem(certificate: x509.Certificate) -> str:
    return certificate.public_bytes(serialization.Encoding.PEM).decode("ascii")


def _format_timestamp(value: _dt.datetime) -> str:
    return value.astimezone(_dt.timezone.utc).isoformat().replace("+00:00", "Z")


def _write_private(path: Path, data: bytes) -> None:
    temporary = path.with_name(f".{path.name}.tmp")
    descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        with os.fdopen(descriptor, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
        os.chmod(path, 0o600)
    except BaseException:
        try:
            temporary.unlink(missing_ok=True)
        except OSError:
            pass
        raise
