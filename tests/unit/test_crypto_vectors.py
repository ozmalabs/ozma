# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Cross-language crypto fixtures shared with the Rust crates and Android.

The fixtures under ``tests/fixtures/crypto`` are the single source of truth for
the Python reference implementation, the Rust verifiers, and the Android JVM
tests. A change to any encoder or MAC domain must update the fixture and every
consumer together.
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import json
from pathlib import Path

import pytest
from cryptography import x509
from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec

from mesh_revocations import canonical_revocation_body
from mobile_enrollment import build_renew_proof_payload
from transport import decrypt_packet, encrypt_packet

pytestmark = pytest.mark.unit

FIXTURES = Path(__file__).resolve().parents[2] / "tests" / "fixtures" / "crypto"


def load_fixture(name: str) -> dict:
    return json.loads((FIXTURES / name).read_text(encoding="utf-8"))


def b64url_decode(value: str) -> bytes:
    padding = "=" * (-len(value) % 4)
    return base64.urlsafe_b64decode(value + padding)


def test_aead_packet_matches_rust_and_python_reference() -> None:
    fixture = load_fixture("aead-packet-v1.json")
    key = bytes.fromhex(fixture["key_hex"])
    seed = bytes.fromhex(fixture["nonce_seed_hex"])
    plaintext = bytes.fromhex(fixture["plaintext_hex"])
    expected = bytes.fromhex(fixture["expected_packet_hex"])

    packet = encrypt_packet(
        key, seed, fixture["counter"], fixture["packet_type"], plaintext
    )

    assert packet == expected
    assert decrypt_packet(key, seed, expected) == (fixture["packet_type"], plaintext)
    assert expected[:2] == bytes([1, fixture["packet_type"]])
    assert expected[2:10] == fixture["counter"].to_bytes(8, "big")


def test_session_token_matches_rust_issuer_fixture() -> None:
    fixture = load_fixture("session-token-st3-hs256-v1.json")
    secret = bytes.fromhex(fixture["secret_hex"])
    domain = bytes.fromhex(fixture["mac_domain_hex"])
    claims_json = fixture["claims_json_utf8"].encode()

    payload = b64url_decode(fixture["expected_payload_b64url"])
    assert payload == claims_json
    assert json.loads(payload) == fixture["claims"]

    signed = "st3-hs256." + fixture["expected_payload_b64url"]
    expected_mac = hmac.new(secret, domain + signed.encode(), hashlib.sha256).digest()
    assert base64.urlsafe_b64encode(expected_mac).rstrip(b"=").decode() == fixture[
        "expected_mac_b64url"
    ]
    assert fixture["expected_token"] == signed + "." + fixture["expected_mac_b64url"]


def test_mobile_renewal_payload_and_ecdsa_proof_match_android_fixture() -> None:
    fixture = load_fixture("mobile-renew-proof-v1.json")
    fields = fixture["fields"]

    payload = build_renew_proof_payload(
        old_cert_fingerprint=fields["old_cert_sha256"],
        new_spki_sha256=fields["new_spki_sha256"],
        user_id=fields["user_id"],
        device_id=fields["device_id"],
        timestamp=fields["timestamp"],
        expires_at=fields["expires_at"],
    )

    assert payload == fixture["payload_utf8"].encode()
    assert payload.hex() == fixture["payload_hex"]
    assert hashlib.sha256(payload).hexdigest() == fixture["payload_sha256"]

    public_key = serialization.load_der_public_key(
        base64.b64decode(fixture["signer_spki_der_b64"])
    )
    signature = base64.b64decode(fixture["signature_der_b64"])
    public_key.verify(signature, payload, ec.ECDSA(hashes.SHA256()))

    tampered = payload.replace(b"device_id=device-1", b"device_id=device-2")
    with pytest.raises(InvalidSignature):
        public_key.verify(signature, tampered, ec.ECDSA(hashes.SHA256()))


def test_revocation_feed_fixture_matches_controller_canonical_body() -> None:
    fixture = load_fixture("revocation-feed-v1.json")
    feed = fixture["feed"]
    expected = fixture["expected"]

    current_ca = x509.load_der_x509_certificate(
        base64.b64decode(fixture["current_ca_der_b64"])
    )
    previous_ca = x509.load_der_x509_certificate(
        base64.b64decode(fixture["previous_ca_der_b64"])
    )
    assert current_ca.fingerprint(hashes.SHA256()).hex() == expected["current_key_id"]
    assert previous_ca.fingerprint(hashes.SHA256()).hex() == expected["previous_key_id"]

    canonical = canonical_revocation_body(
        issued_at=feed["issued_at"],
        expires_at=feed["expires_at"],
        key_id=feed["key_id"],
        entries=feed["revoked"],
    )
    assert base64.b64decode(feed["signed_payload"]) == canonical
    assert hashlib.sha256(canonical).hexdigest() == feed["content_hash"]

    by_key = {entry["key_id"]: entry for entry in feed["signatures"]}
    for ca in (current_ca, previous_ca):
        key_id = ca.fingerprint(hashes.SHA256()).hex()
        entry = by_key[key_id]
        payload = base64.b64decode(entry["signed_payload"])
        assert hashlib.sha256(payload).hexdigest() == entry["content_hash"]
        ca.public_key().verify(
            base64.b64decode(entry["signature"]),
            payload,
            ec.ECDSA(hashes.SHA256()),
        )

    assert [entry["fingerprint"] for entry in feed["revoked"]] == [
        expected["revoked"][0]["fingerprint"]
    ]
    assert [entry["serial"] for entry in feed["revoked"]] == [
        expected["revoked"][0]["serial"]
    ]
