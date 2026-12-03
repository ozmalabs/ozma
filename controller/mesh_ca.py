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
import os
import threading
from dataclasses import dataclass
from pathlib import Path

from cryptography import x509
from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

DEFAULT_CA_DIR = Path(__file__).resolve().parent / "mesh_ca"
CA_CERT_FILE = "mesh-ca.cert.pem"
CA_KEY_FILE = "mesh-ca.key.pem"
DEFAULT_CA_VALIDITY_DAYS = 3650  # ten years
DEFAULT_NODE_VALIDITY_DAYS = 90
MAX_NODE_VALIDITY_DAYS = 365
MAX_CSR_BYTES = 64 * 1024
CLOCK_SKEW = _dt.timedelta(minutes=5)
CA_COMMON_NAME = "Ozma Mesh CA"
CA_ORGANISATION = "Ozma"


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

    def to_dict(self) -> dict[str, str]:
        return {
            "mesh_ca_certificate": self.certificate_pem,
            "mesh_ca_chain": self.chain_pem,
            "mesh_ca_expires_at": _format_timestamp(self.expires_at),
            "mesh_ca_fingerprint": self.ca_fingerprint,
        }


@dataclass(frozen=True)
class MeshCaStatus:
    """Public, key-free CA status for node prefetch and rotation checks."""

    ca_fingerprint: str
    certificate_pem: str
    expires_at: _dt.datetime

    def to_dict(self) -> dict[str, str]:
        return {
            "mesh_ca_fingerprint": self.ca_fingerprint,
            "mesh_ca_certificate": self.certificate_pem,
            "mesh_ca_expires_at": _format_timestamp(self.expires_at),
        }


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
                self._create(certificate_path, key_path)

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
        return MeshCaStatus(
            ca_fingerprint=self.fingerprint,
            certificate_pem=self.certificate_pem(),
            expires_at=self._certificate.not_valid_after_utc,
        )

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
            chain_pem=self.certificate_pem(),
            expires_at=not_after,
            ca_fingerprint=self.fingerprint,
        )

    # ── internals ───────────────────────────────────────────────────────────

    def _ensure(self) -> None:
        if self._certificate is None:
            self.initialise()

    def _load(self, certificate_path: Path, key_path: Path) -> None:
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
            certificate.public_key().public_numbers()
            != key.public_key().public_numbers()
        ):
            raise MeshCaError(
                "mesh_ca_invalid", "mesh CA private key does not match the certificate"
            )
        try:
            basic = certificate.extensions.get_extension_for_class(x509.BasicConstraints)
        except x509.ExtensionNotFound as error:
            raise MeshCaError("mesh_ca_invalid", "mesh CA certificate has no CA constraint") from error
        if not basic.value.ca:
            raise MeshCaError("mesh_ca_invalid", "mesh CA certificate is not a CA")
        self._certificate = certificate
        self._key = key
        self._fingerprint = _fingerprint(certificate)

    def _create(self, certificate_path: Path, key_path: Path) -> None:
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
        key_pem = key.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        )
        try:
            _write_private(key_path, key_pem)
            _write_private(certificate_path, _pem(certificate).encode("ascii"))
        except OSError as error:
            raise MeshCaError("mesh_ca_io", f"write mesh CA pair: {error}") from error
        self._certificate = certificate
        self._key = key
        self._fingerprint = _fingerprint(certificate)


def _validate_node_id(node_id: str) -> str:
    node_id = (node_id or "").strip()
    if not node_id or len(node_id.encode("utf-8")) > 255:
        raise MeshCaError(
            "mesh_ca_node_id_invalid", "mesh node id must be 1-255 bytes"
        )
    if any(ord(char) < 32 or ord(char) == 127 for char in node_id):
        raise MeshCaError(
            "mesh_ca_node_id_invalid", "mesh node id must not contain control characters"
        )
    return node_id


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
