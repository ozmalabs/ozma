# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Mesh CA revocation feed, rotation overlap, and enrollment auth."""

from __future__ import annotations

import base64
import datetime as dt
import json
from pathlib import Path
from types import SimpleNamespace

import pytest
from cryptography import x509
from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import NameOID

from config import Config
from mesh_ca import MeshCaError, MeshCaIssuer
from mesh_revocations import (
    MeshRevocationError,
    MeshRevocationStore,
    canonical_revocation_body,
    content_hash,
    normalise_fingerprint,
    parse_timestamp,
)

pytestmark = pytest.mark.unit

NODE_ID = "node-a"


def _csr(node_id: str = NODE_ID) -> str:
    key = ec.generate_private_key(ec.SECP256R1())
    subject = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, node_id)])
    csr = (
        x509.CertificateSigningRequestBuilder()
        .subject_name(subject)
        .add_extension(
            x509.SubjectAlternativeName([x509.DNSName(node_id)]), critical=False
        )
        .sign(key, hashes.SHA256())
    )
    return csr.public_bytes(serialization.Encoding.PEM).decode("ascii")


def _issuer(directory: Path) -> MeshCaIssuer:
    issuer = MeshCaIssuer(directory)
    issuer.initialise()
    return issuer


def _ca_key(directory: Path) -> ec.EllipticCurvePrivateKey:
    key = serialization.load_pem_private_key(
        (directory / "mesh-ca.key.pem").read_bytes(), password=None
    )
    assert isinstance(key, ec.EllipticCurvePrivateKey)
    return key


def _verify_feed(issuer: MeshCaIssuer, feed: dict) -> dict:
    payload = base64.b64decode(feed["signed_payload"])
    assert feed["content_hash"] == content_hash(payload)
    certificate = x509.load_pem_x509_certificate(issuer.certificate_pem().encode())
    certificate.public_key().verify(
        base64.b64decode(feed["signature"]), payload, ec.ECDSA(hashes.SHA256())
    )
    body = json.loads(payload)
    assert body["key_id"] == issuer.fingerprint
    return body


def test_revoke_unrevoke_persists_across_reload(tmp_path):
    store = MeshRevocationStore(tmp_path)
    entry = store.revoke("ab" * 32, 7, "stolen")
    assert entry.serial == "7"
    assert store.is_revoked("ab" * 32)
    assert store.is_revoked("00" * 32, 7)

    reopened = MeshRevocationStore(tmp_path)
    assert reopened.is_revoked("ab" * 32)
    assert reopened.entries()[0].reason == "stolen"
    assert reopened.unrevoke("ab" * 32)
    assert not reopened.unrevoke("ab" * 32)
    assert MeshRevocationStore(tmp_path).entries() == []

    with pytest.raises(MeshRevocationError) as error:
        store.revoke("not-a-fingerprint")
    assert error.value.code == "mesh_revocation_fingerprint_invalid"


def test_signed_feed_verifies_and_rejects_tampering(tmp_path):
    issuer = _issuer(tmp_path / "ca")
    store = MeshRevocationStore(issuer.directory)
    store.revoke("cd" * 32, 9, "lost")

    feed = issuer.sign_revocation_feed(store.entries(), ttl_seconds=120)
    assert feed["signature_algorithm"] == "ecdsa-p256-sha256"
    assert feed["key_id"] == issuer.fingerprint
    body = _verify_feed(issuer, feed)
    assert body["revoked"] == [
        {"fingerprint": "cd" * 32, "serial": "9", "reason": "lost"}
    ]
    issued_at = parse_timestamp(feed["issued_at"])
    expires_at = parse_timestamp(feed["expires_at"])
    assert expires_at - issued_at == dt.timedelta(seconds=120)

    # A feed minted before the current time is already expired; nodes compare
    # expires_at and must keep their previous revocation set.
    old = issuer.sign_revocation_feed(
        store.entries(), ttl_seconds=60, now=issued_at - dt.timedelta(hours=1)
    )
    assert parse_timestamp(old["expires_at"]) < dt.datetime.now(dt.timezone.utc)

    tampered = dict(feed)
    payload = json.loads(base64.b64decode(feed["signed_payload"]))
    payload["revoked"] = []
    tampered["signed_payload"] = base64.b64encode(
        json.dumps(payload, sort_keys=True, separators=(",", ":")).encode()
    ).decode()
    with pytest.raises(AssertionError):
        _verify_feed(issuer, tampered)

    bad_signature = dict(feed)
    signature = bytearray(base64.b64decode(feed["signature"]))
    signature[-1] ^= 0xFF
    bad_signature["signature"] = base64.b64encode(bytes(signature)).decode()
    certificate = x509.load_pem_x509_certificate(issuer.certificate_pem().encode())
    with pytest.raises(InvalidSignature):
        certificate.public_key().verify(
            base64.b64decode(bad_signature["signature"]),
            base64.b64decode(feed["signed_payload"]),
            ec.ECDSA(hashes.SHA256()),
        )


def test_feed_canonical_body_is_stable_and_order_independent():
    entry = {"fingerprint": "ef" * 32, "serial": "10", "reason": "x"}
    first = canonical_revocation_body(
        issued_at="2026-01-01T00:00:00Z",
        expires_at="2026-01-01T00:05:00Z",
        key_id="aa" * 32,
        entries=[entry],
    )
    second = canonical_revocation_body(
        issued_at="2026-01-01T00:00:00Z",
        expires_at="2026-01-01T00:05:00Z",
        key_id="aa" * 32,
        entries=[dict(reversed(list(entry.items())))],
    )
    assert first == second
    assert content_hash(first) == content_hash(second)


def test_rotation_overlap_advertises_both_cas_then_retires_previous(tmp_path):
    issuer = _issuer(tmp_path / "ca")
    old_fingerprint = issuer.fingerprint
    old_leaf = issuer.sign_csr(_csr(), NODE_ID)

    rotated = issuer.rotate(overlap_seconds=3600)
    assert rotated.ca_fingerprint == issuer.fingerprint != old_fingerprint
    # The chain carries the current CA first and the previous CA second.
    assert issuer.chain_pem().count("BEGIN CERTIFICATE") == 2
    assert rotated.previous_ca_fingerprint == old_fingerprint
    assert rotated.previous_ca_not_after is not None

    new_leaf = issuer.sign_csr(_csr(), NODE_ID)
    new_ca = x509.load_pem_x509_certificate(issuer.certificate_pem().encode())
    new_leaf_cert = x509.load_pem_x509_certificate(new_leaf.certificate_pem.encode())
    assert new_leaf_cert.issuer == new_ca.subject
    assert new_leaf.previous_ca_not_after is not None

    # The pre-rotation leaf still verifies against the archived previous CA.
    old_ca = x509.load_pem_x509_certificate(old_leaf.chain_pem.encode())
    old_cert = x509.load_pem_x509_certificate(old_leaf.certificate_pem.encode())
    assert old_cert.issuer == old_ca.subject

    issuer.set_overlap(0)
    assert issuer.chain_pem().count("BEGIN CERTIFICATE") == 1
    assert issuer.status().previous_ca_not_after is None


def test_rotation_requires_a_previous_ca_to_set_overlap(tmp_path):
    issuer = _issuer(tmp_path / "ca")
    with pytest.raises(MeshCaError) as error:
        issuer.set_overlap(60)
    assert error.value.code == "mesh_ca_no_previous"


def _client(tmp_path, issuer, *, auth_enabled=False, token: str = ""):
    from fastapi.testclient import TestClient
    from api import build_app
    from auth import AuthConfig
    from scenarios import ScenarioManager
    from state import AppState

    state = AppState(node_token_store_path=tmp_path / "node_tokens.json")
    if token:
        state.set_node_token(NODE_ID, token, source="enrollment")
    app = build_app(
        state,
        ScenarioManager(tmp_path / "scenarios.json", state),
        auth_config=AuthConfig(enabled=auth_enabled),
        mesh_ca=SimpleNamespace(
            controller_keypair=SimpleNamespace(public_key=b"test-public-key")
        ),
        mesh_ca_issuer=issuer,
    )
    return TestClient(app), state


def _payload(csr: str = "", node_id: str = NODE_ID) -> dict:
    return {"id": node_id, "host": "10.0.0.10", "port": 7331, "mesh_ca_csr": csr}


def test_node_token_required_for_enrollment_feed_and_turn(tmp_path, monkeypatch):
    issuer = _issuer(tmp_path / "ca")
    token = "node-secret-token"
    client, _state = _client(tmp_path, issuer, auth_enabled=True, token=token)
    headers = {"Authorization": f"Bearer {token}"}
    csr = _csr()

    rejections = [
        client.post("/api/v1/mesh/ca/enroll", json={"node_id": NODE_ID, "csr": csr}),
        client.get("/api/v1/mesh/ca/revocations"),
        client.get("/api/v1/turn/credentials", params={"node_id": NODE_ID}),
    ]
    for rejected in rejections:
        assert rejected.status_code == 401
        assert rejected.json()["detail"]["code"] == "mesh_node_token_required"

    issued = client.post(
        "/api/v1/mesh/ca/enroll",
        json={"node_id": NODE_ID, "csr": csr},
        headers=headers,
    )
    assert issued.status_code == 200
    assert issued.json()["mesh_ca_chain"].count("BEGIN CERTIFICATE") == 1
    assert issued.json()["mesh_ca_not_after"].endswith("Z")
    assert "PRIVATE KEY" not in issued.text

    feed = client.get("/api/v1/mesh/ca/revocations", headers=headers)
    assert feed.status_code == 200
    assert feed.json()["key_id"] == issuer.fingerprint
    assert "revoked" in feed.json()

    expired = client.get(
        "/api/v1/turn/credentials",
        params={"node_id": NODE_ID},
        headers={"Authorization": "Bearer expired"},
    )
    assert expired.status_code == 401


def test_registration_returns_a_one_time_enrollment_token(tmp_path):
    issuer = _issuer(tmp_path / "ca")
    client, state = _client(tmp_path, issuer, auth_enabled=True)

    response = client.post("/api/v1/nodes/register", json=_payload(_csr()))
    assert response.status_code == 200
    body = response.json()
    token = body["node_enrollment_token"]
    assert body["node_enrollment_token_required"] is True
    assert state.node_tokens.get(NODE_ID) == token

    headers = {"Authorization": f"Bearer {token}"}
    assert client.get("/api/v1/mesh/ca/revocations", headers=headers).status_code == 200
    # Re-registration never reveals the stored token again.
    again = client.post("/api/v1/nodes/register", json=_payload())
    assert again.status_code == 200
    assert "node_enrollment_token" not in again.json()


def test_admin_enrollment_token_endpoint_provisions_before_registration(
    tmp_path, monkeypatch
):
    import api as controller_api

    monkeypatch.setattr(
        controller_api,
        "verify_jwt",
        lambda token, _key: (
            {"sub": "admin", "scopes": ["admin", "write", "read"]}
            if token == "admin-token"
            else None
        ),
    )
    issuer = _issuer(tmp_path / "ca")
    client, _state = _client(tmp_path, issuer, auth_enabled=True)
    admin = {"Authorization": "Bearer admin-token"}

    response = client.post(
        "/api/v1/mesh/ca/enrollment-token",
        json={"node_id": "new-node"},
        headers=admin,
    )
    assert response.status_code == 200
    token = response.json()["token"]
    assert response.json()["token_returned_once"] is True

    enroll = client.post(
        "/api/v1/mesh/ca/enroll",
        json={"node_id": "new-node", "csr": _csr("new-node")},
        headers={"Authorization": f"Bearer {token}"},
    )
    assert enroll.status_code == 200


def test_admin_revoke_and_unrevoke_end_to_end(tmp_path):
    issuer = _issuer(tmp_path / "ca")
    client, _state = _client(tmp_path, issuer)
    csr = _csr()

    issued = client.post(
        "/api/v1/mesh/ca/enroll", json={"node_id": NODE_ID, "csr": csr}
    )
    assert issued.status_code == 200
    fingerprint = x509.load_pem_x509_certificate(
        issued.json()["mesh_ca_certificate"].encode()
    )
    leaf_fingerprint = fingerprint.fingerprint(hashes.SHA256()).hex()
    leaf_serial = format(fingerprint.serial_number, "x")

    revoked = client.post(
        "/api/v1/mesh/ca/revoke",
        json={"node_id": NODE_ID, "reason": "test"},
    )
    assert revoked.status_code == 200
    assert revoked.json()["revoked"]["fingerprint"] == leaf_fingerprint
    assert revoked.json()["revoked"]["serial"] == leaf_serial

    feed = client.get("/api/v1/mesh/ca/revocations")
    assert feed.status_code == 200
    signed = _verify_feed(issuer, feed.json())
    assert signed["revoked"][0]["fingerprint"] == leaf_fingerprint

    removed = client.post(
        "/api/v1/mesh/ca/unrevoke", json={"fingerprint": leaf_fingerprint}
    )
    assert removed.status_code == 200
    assert removed.json()["unrevoked"] is True
    assert _verify_feed(
        issuer, client.get("/api/v1/mesh/ca/revocations").json()
    )["revoked"] == []


def test_config_reads_mesh_ca_settings(monkeypatch):
    monkeypatch.setenv("OZMA_MESH_CA_DIR", "/tmp/ozma-mesh-ca")
    config = Config.from_env()
    assert config.mesh_ca_enabled is True
    assert normalise_fingerprint("AA" * 32) == "aa" * 32
