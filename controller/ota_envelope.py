# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Versioned, domain-separated OTA release envelope (``ozma-ota-v2``).

Both :mod:`update_manager` (verification) and
``controller/scripts/sign_release.py`` (signing) use this module so the
canonical payload can never drift between the two sides. The legacy raw
artifact signature is intentionally not produced here; it exists only behind
an explicit migration flag in the verifier.

Envelope shape::

    {
      "payload": {
        "format": "ozma-ota-v2",
        "envelope_version": 2,
        "algorithm": "ed25519" | "ml-dsa-65-v1",
        "key_id": "...",
        "channel": "stable",
        "release_id": "...",
        "version": "1.2.3",
        "sha256": "<64 lowercase hex>",
        "issued_at": 1760000000,
        "expires_at": 1760086400
      },
      "signature": "<base64>"
    }

The signature covers ``b"ozma-ota-v2\\0" || suite_byte || canonical_json``.
"""

from __future__ import annotations

import base64
import binascii
import hashlib
import json
import time
from typing import Any

OTA_FORMAT = "ozma-ota-v2"
OTA_ENVELOPE_VERSION = 2
OTA_DOMAIN = b"ozma-ota-v2\0"
ED25519 = "ed25519"
ML_DSA_65 = "ml-dsa-65-v1"
ALGORITHMS = (ED25519, ML_DSA_65)
PROFILE_SUITE_BYTES = {ED25519: 0x01, ML_DSA_65: 0x02}
SIGNATURE_LENGTHS = {ED25519: 64, ML_DSA_65: 3309}
MAX_FUTURE_SKEW_SECS = 300

try:  # pragma: no cover - availability depends on the deployment
    from cryptography.hazmat.primitives import serialization as _serialization
    from cryptography.hazmat.primitives.asymmetric.mldsa import MLDSA65PrivateKey
    from cryptography.hazmat.primitives.asymmetric.mldsa import MLDSA65PublicKey

    HAVE_ML_DSA = True
except ImportError:  # pragma: no cover
    _serialization = None
    MLDSA65PrivateKey = None  # type: ignore[assignment]
    MLDSA65PublicKey = None  # type: ignore[assignment]
    HAVE_ML_DSA = False

try:
    from transport import IdentityKeyPair
except ImportError:  # pragma: no cover - direct module import path
    IdentityKeyPair = None  # type: ignore[assignment]


class OtaEnvelopeError(Exception):
    """Typed envelope failure. ``code`` is stable for API mapping."""

    def __init__(self, code: str, detail: str) -> None:
        super().__init__(detail)
        self.code = code
        self.detail = detail


def canonical_json(value: Any) -> bytes:
    return json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")


def _suite(algorithm: str) -> int:
    try:
        return PROFILE_SUITE_BYTES[algorithm]
    except KeyError:
        raise OtaEnvelopeError(
            "algorithm", f"unsupported OTA signature algorithm: {algorithm!r}"
        ) from None


def signing_message(payload: dict[str, Any]) -> bytes:
    return OTA_DOMAIN + bytes([_suite(str(payload.get("algorithm", "")))]) + canonical_json(payload)


def build_payload(
    *,
    artifact_sha256: str,
    version: str,
    channel: str,
    release_id: str,
    algorithm: str,
    key_id: str,
    issued_at: int | None = None,
    expires_at: int | None = None,
    now: int | None = None,
) -> dict[str, Any]:
    current = int(now if now is not None else time.time())
    issued = int(issued_at if issued_at is not None else current)
    expires = int(expires_at if expires_at is not None else issued + 90 * 24 * 3600)
    digest = str(artifact_sha256 or "").strip().lower()
    if len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
        raise OtaEnvelopeError("hash", "artifact sha256 must be 64 lowercase hex characters")
    if expires <= issued:
        raise OtaEnvelopeError("expiry", "OTA envelope expiry must follow issued_at")
    if not release_id or not version or not key_id:
        raise OtaEnvelopeError("metadata", "release id, version and key id are required")
    return {
        "format": OTA_FORMAT,
        "envelope_version": OTA_ENVELOPE_VERSION,
        "algorithm": algorithm,
        "key_id": key_id,
        "channel": channel,
        "release_id": release_id,
        "version": version,
        "sha256": digest,
        "issued_at": issued,
        "expires_at": expires,
    }


def sign_payload(payload: dict[str, Any], private_key: Any) -> str:
    """Sign a built payload and return strict base64.

    ``private_key`` may be a :class:`transport.IdentityKeyPair`, cryptography
    ML-DSA key object, or bytes (64-byte libsodium Ed25519 or PEM for ML-DSA).
    """
    algorithm = str(payload.get("algorithm", ""))
    message = signing_message(payload)
    if algorithm == ED25519:
        if IdentityKeyPair is None:
            raise OtaEnvelopeError("crypto", "Ed25519 backend is unavailable")
        if isinstance(private_key, (bytes, bytearray)):
            key = IdentityKeyPair.from_private_bytes(bytes(private_key))
        elif hasattr(private_key, "sign") and hasattr(private_key, "public_key"):
            key = private_key
        else:
            raise OtaEnvelopeError("key", "invalid Ed25519 private key")
        signature = key.sign(message)
    elif algorithm == ML_DSA_65:
        if not HAVE_ML_DSA:
            raise OtaEnvelopeError("crypto", "ML-DSA-65 backend is unavailable")
        key = private_key
        if isinstance(private_key, (bytes, bytearray)):
            try:
                key = _serialization.load_pem_private_key(bytes(private_key), password=None)
            except (ValueError, TypeError) as exc:
                raise OtaEnvelopeError("key", f"invalid ML-DSA-65 private key: {exc}") from None
        if not isinstance(key, MLDSA65PrivateKey):
            raise OtaEnvelopeError("key", "private key is not an ML-DSA-65 key")
        signature = key.sign(message)
    else:
        raise OtaEnvelopeError("algorithm", f"unsupported OTA signature algorithm: {algorithm!r}")
    if len(signature) != SIGNATURE_LENGTHS[algorithm]:
        raise OtaEnvelopeError("signature", "unexpected OTA signature length")
    return base64.b64encode(signature).decode("ascii")


def build_envelope(payload: dict[str, Any], private_key: Any) -> dict[str, Any]:
    return {"payload": payload, "signature": sign_payload(payload, private_key)}


def _decode_signature(value: Any, algorithm: str) -> bytes:
    if not isinstance(value, str) or not value.strip():
        raise OtaEnvelopeError("missing", "OTA envelope is missing its signature")
    try:
        raw = base64.b64decode(value.strip(), validate=True)
    except (binascii.Error, ValueError) as exc:
        raise OtaEnvelopeError("malformed", f"OTA signature is not strict base64: {exc}") from None
    if len(raw) != SIGNATURE_LENGTHS[algorithm]:
        raise OtaEnvelopeError(
            "length",
            f"OTA {algorithm} signature must be {SIGNATURE_LENGTHS[algorithm]} bytes, got {len(raw)}",
        )
    return raw


def verify_signature(
    algorithm: str, public_key: bytes, payload: dict[str, Any], signature: bytes
) -> bool:
    message = signing_message(payload)
    if algorithm == ED25519:
        if IdentityKeyPair is None or len(public_key) != 32:
            return False
        try:
            return bool(IdentityKeyPair.verify(message, signature, public_key))
        except Exception:  # noqa: BLE001 - fail closed
            return False
    if algorithm == ML_DSA_65:
        if not HAVE_ML_DSA or len(public_key) != 1952:
            return False
        try:
            MLDSA65PublicKey.from_public_bytes(public_key).verify(signature, message)
            return True
        except Exception:  # noqa: BLE001 - fail closed
            return False
    return False


def verify_envelope(
    envelope: Any,
    *,
    public_key: bytes,
    algorithm: str,
    key_id: str,
    now: int,
    expected_sha256: str | None = None,
    expected_version: str | None = None,
    expected_release_id: str | None = None,
    expected_channel: str | None = None,
) -> tuple[dict[str, Any], bytes]:
    """Verify an ``ozma-ota-v2`` envelope and return ``(payload, signature)``.

    Every metadata field is checked before the signature; the signature itself
    is then checked over the canonical payload, so callers may additionally
    compare the returned fields to their own request.
    """
    if not isinstance(envelope, dict):
        raise OtaEnvelopeError("malformed", "OTA envelope must be an object")
    payload = envelope.get("payload")
    if not isinstance(payload, dict):
        raise OtaEnvelopeError("malformed", "OTA envelope is missing its payload")
    if payload.get("format") != OTA_FORMAT:
        raise OtaEnvelopeError("format", "OTA envelope format is not ozma-ota-v2")
    if payload.get("envelope_version") != OTA_ENVELOPE_VERSION:
        raise OtaEnvelopeError("version", "unsupported OTA envelope version")
    envelope_algorithm = str(payload.get("algorithm", ""))
    if envelope_algorithm != algorithm:
        raise OtaEnvelopeError(
            "algorithm",
            f"OTA envelope algorithm {envelope_algorithm!r} does not match configured {algorithm!r}",
        )
    if str(payload.get("key_id", "")) != key_id:
        raise OtaEnvelopeError("key_id", "OTA envelope key id does not match the trust policy")
    if expected_channel is not None and str(payload.get("channel", "")) != expected_channel:
        raise OtaEnvelopeError("channel", "OTA envelope channel does not match")
    digest = str(payload.get("sha256", ""))
    if len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
        raise OtaEnvelopeError("hash", "OTA envelope sha256 is malformed")
    if expected_sha256 is not None and digest != str(expected_sha256).strip().lower():
        raise OtaEnvelopeError("hash", "OTA envelope sha256 does not match the request")
    if expected_version is not None and str(payload.get("version", "")) != str(expected_version):
        raise OtaEnvelopeError("release", "OTA envelope version does not match the request")
    if expected_release_id is not None and str(payload.get("release_id", "")) != str(
        expected_release_id
    ):
        raise OtaEnvelopeError("release", "OTA envelope release id does not match the request")
    issued_raw = payload.get("issued_at")
    expires_raw = payload.get("expires_at")
    if (
        isinstance(issued_raw, bool)
        or isinstance(expires_raw, bool)
        or not isinstance(issued_raw, int)
        or not isinstance(expires_raw, int)
    ):
        raise OtaEnvelopeError("time", "OTA envelope timestamps must be integers")
    if expires_raw <= issued_raw:
        raise OtaEnvelopeError("time", "OTA envelope expiry must follow issued_at")
    if issued_raw > now + MAX_FUTURE_SKEW_SECS:
        raise OtaEnvelopeError("time", "OTA envelope was issued in the future")
    if expires_raw <= now:
        raise OtaEnvelopeError("expired", "OTA envelope has expired")
    signature = _decode_signature(envelope.get("signature"), envelope_algorithm)
    if not verify_signature(envelope_algorithm, bytes(public_key), payload, signature):
        raise OtaEnvelopeError("signature", "OTA envelope signature is invalid")
    return payload, signature


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()
