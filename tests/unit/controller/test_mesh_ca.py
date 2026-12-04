# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Controller X.509 mesh CA and QUIC enrollment responses."""

from __future__ import annotations

import datetime as dt
import os
from pathlib import Path

import pytest
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import NameOID

from config import Config
from mesh_ca import (
    CA_CERT_FILE,
    CA_KEY_FILE,
    MeshCaError,
    MeshCaIssuer,
)

pytestmark = pytest.mark.unit

NODE_ID = "node-a"


def _csr(node_id: str = NODE_ID, san: str | None = None) -> tuple[str, ec.EllipticCurvePrivateKey]:
    key = ec.generate_private_key(ec.SECP256R1())
    subject = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, node_id)])
    csr = (
        x509.CertificateSigningRequestBuilder()
        .subject_name(subject)
        .add_extension(
            x509.SubjectAlternativeName([x509.DNSName(san or node_id)]), critical=False
        )
        .sign(key, hashes.SHA256())
    )
    return csr.public_bytes(serialization.Encoding.PEM).decode("ascii"), key


def _issuer(directory: Path, validity_days: int = 90) -> MeshCaIssuer:
    issuer = MeshCaIssuer(directory, validity_days)
    issuer.initialise()
    return issuer


def _payload(csr: str = "", node_id: str = NODE_ID, token: str = "") -> dict:
    payload = {"id": node_id, "host": "10.0.0.10", "port": 7331, "mesh_ca_csr": csr}
    if token:
        payload["mesh_enrollment_token"] = token
    return payload


def _provision(client, node_id: str, csr: str) -> str:
    response = client.post(
        "/api/v1/mesh/ca/enrollment-token",
        json={"node_id": node_id, "csr": csr},
    )
    assert response.status_code == 200, response.text
    return response.json()["token"]


def test_ca_is_created_once_with_private_permissions(tmp_path):
    directory = tmp_path / "ca"
    first = _issuer(directory)
    assert first.fingerprint == first.fingerprint.lower()
    assert len(first.fingerprint) == 64

    certificate = x509.load_pem_x509_certificate((directory / CA_CERT_FILE).read_bytes())
    basic = certificate.extensions.get_extension_for_class(x509.BasicConstraints)
    assert basic.value.ca is True
    assert certificate.not_valid_after_utc - certificate.not_valid_before_utc > dt.timedelta(days=3600)

    second = _issuer(directory)
    assert second.fingerprint == first.fingerprint
    assert second.certificate_pem() == first.certificate_pem()

    if os.name == "posix":
        assert (directory.stat().st_mode & 0o777) == 0o700
        for name in (CA_CERT_FILE, CA_KEY_FILE):
            assert ((directory / name).stat().st_mode & 0o777) == 0o600


def test_sign_csr_returns_leaf_and_chain(tmp_path):
    issuer = _issuer(tmp_path, validity_days=30)
    csr_pem, key = _csr()

    issued = issuer.sign_csr(csr_pem, NODE_ID)
    leaf = x509.load_pem_x509_certificate(issued.certificate_pem.encode())
    chain = x509.load_pem_x509_certificate(issued.chain_pem.encode())

    assert leaf.subject == x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, NODE_ID)])
    assert leaf.issuer == chain.subject
    assert issued.ca_fingerprint == issuer.fingerprint
    assert leaf.public_key().public_numbers() == key.public_key().public_numbers()
    sans = leaf.extensions.get_extension_for_class(x509.SubjectAlternativeName)
    assert sans.value.get_values_for_type(x509.DNSName) == [NODE_ID]
    assert dt.timedelta(days=29) < leaf.not_valid_after_utc - dt.datetime.now(
        dt.timezone.utc
    ) < dt.timedelta(days=31)
    assert issued.expires_at == leaf.not_valid_after_utc

    body = issued.to_dict()
    assert body["mesh_ca_certificate"] == issued.certificate_pem
    assert body["mesh_ca_chain"] == issuer.certificate_pem()
    assert body["mesh_ca_expires_at"].endswith("Z")


def test_foreign_san_and_foreign_cn_are_typed_rejections(tmp_path):
    issuer = _issuer(tmp_path)

    foreign_san, _ = _csr(NODE_ID, san="node-b")
    with pytest.raises(MeshCaError) as error:
        issuer.sign_csr(foreign_san, NODE_ID)
    assert error.value.code == "mesh_ca_node_mismatch"

    foreign_cn, _ = _csr("node-b", san=NODE_ID)
    with pytest.raises(MeshCaError) as error:
        issuer.sign_csr(foreign_cn, NODE_ID)
    assert error.value.code == "mesh_ca_node_mismatch"

    with pytest.raises(MeshCaError) as error:
        issuer.sign_csr("not a csr", NODE_ID)
    assert error.value.code == "mesh_ca_csr_malformed"

    with pytest.raises(MeshCaError) as error:
        issuer.sign_csr("", NODE_ID)
    assert error.value.code == "mesh_ca_csr_missing"


def test_ca_can_be_disabled_and_missing_dir_defaults_off():
    assert MeshCaIssuer.from_settings("", 90, False) is None
    env = dict(os.environ)
    try:
        os.environ.pop("OZMA_MESH_CA_ENABLED", None)
        os.environ["OZMA_MESH_CA_DIR"] = ""
        config = Config.from_env()
        assert config.mesh_ca_enabled is False
        os.environ["OZMA_MESH_CA_DIR"] = "/tmp/ozma-test-ca"
        config = Config.from_env()
        assert config.mesh_ca_enabled is True
        os.environ["OZMA_MESH_CA_ENABLED"] = "0"
        config = Config.from_env()
        assert config.mesh_ca_enabled is False
    finally:
        os.environ.clear()
        os.environ.update(env)


def _client(tmp_path, issuer=None, *, enabled=True):
    from fastapi.testclient import TestClient
    from api import build_app
    from scenarios import ScenarioManager
    from state import AppState

    state = AppState()
    app = build_app(
        state,
        ScenarioManager(tmp_path / "scenarios.json", state),
        mesh_ca_issuer=issuer,
    )
    return TestClient(app)


def test_registration_response_carries_issued_certificate(tmp_path):
    issuer = _issuer(tmp_path / "ca")
    client = _client(tmp_path, issuer)
    csr_pem, _ = _csr()
    token = _provision(client, NODE_ID, csr_pem)

    response = client.post(
        "/api/v1/nodes/register", json=_payload(csr_pem, token=token)
    )

    assert response.status_code == 200
    body = response.json()
    assert body["mesh_ca_certificate"].startswith("-----BEGIN CERTIFICATE-----")
    assert body["mesh_ca_chain"].startswith("-----BEGIN CERTIFICATE-----")
    assert body["mesh_ca_expires_at"].endswith("Z")
    assert body["mesh_ca_fingerprint"] == issuer.fingerprint
    assert "PRIVATE KEY" not in response.text
    assert "mesh_ca_certificate" not in body["node"]


def test_unauthenticated_registration_never_obtains_a_certificate(tmp_path):
    issuer = _issuer(tmp_path / "ca")
    client = _client(tmp_path, issuer)
    csr_pem, _ = _csr()

    for body in (
        _payload(csr_pem),
        _payload(csr_pem, token="not-an-enrollment-token"),
    ):
        response = client.post("/api/v1/nodes/register", json=body)
        assert response.status_code == 200
        assert "mesh_ca_certificate" not in response.json()
        assert "mesh_ca_chain" not in response.json()


def test_registration_uses_the_mesh_node_id_for_the_csr(tmp_path):
    issuer = _issuer(tmp_path / "ca")
    client = _client(tmp_path, issuer)
    csr_pem, _ = _csr("mesh-node-a")
    token = _provision(client, "mesh-node-a", csr_pem)

    response = client.post(
        "/api/v1/nodes/register",
        json=_payload(
            csr_pem,
            node_id="mesh-node-a._ozma._udp.local.",
            token=token,
        )
        | {"mesh_node_id": "mesh-node-a"},
    )

    assert response.status_code == 200
    leaf = x509.load_pem_x509_certificate(
        response.json()["mesh_ca_certificate"].encode()
    )
    sans = leaf.extensions.get_extension_for_class(x509.SubjectAlternativeName)
    assert sans.value.get_values_for_type(x509.DNSName) == ["mesh-node-a"]


def test_registration_with_bad_csr_still_succeeds_without_ca_fields(tmp_path):
    issuer = _issuer(tmp_path / "ca")
    client = _client(tmp_path, issuer)
    foreign, _ = _csr("node-b")
    token = _provision(client, NODE_ID, _csr()[0])

    response = client.post(
        "/api/v1/nodes/register", json=_payload(foreign, token=token)
    )

    assert response.status_code == 200
    body = response.json()
    assert "mesh_ca_certificate" not in body
    assert "mesh_ca_chain" not in body


def test_registration_without_ca_omits_fields(tmp_path):
    client = _client(tmp_path, None)
    csr_pem, _ = _csr()
    response = client.post("/api/v1/nodes/register", json=_payload(csr_pem))
    assert response.status_code == 200
    assert "mesh_ca_certificate" not in response.json()


def test_enrollment_endpoint_and_status(tmp_path):
    issuer = _issuer(tmp_path / "ca")
    client = _client(tmp_path, issuer)
    csr_pem, _ = _csr()
    token = _provision(client, NODE_ID, csr_pem)
    headers = {"Authorization": f"Bearer {token}"}

    status = client.get("/api/v1/mesh/ca")
    assert status.status_code == 200
    assert status.json()["mesh_ca_fingerprint"] == issuer.fingerprint
    assert "PRIVATE KEY" not in status.text

    # A foreign CSR is rejected before the token is consumed.
    foreign, _ = _csr("node-b")
    rejected = client.post(
        "/api/v1/mesh/ca/enroll",
        json={"node_id": NODE_ID, "csr": foreign},
        headers=headers,
    )
    assert rejected.status_code == 400
    assert rejected.json()["detail"]["code"] == "mesh_ca_node_mismatch"

    response = client.post(
        "/api/v1/mesh/ca/enroll",
        json={"node_id": NODE_ID, "csr": csr_pem},
        headers=headers,
    )
    assert response.status_code == 200
    assert response.json()["mesh_ca_certificate"].startswith(
        "-----BEGIN CERTIFICATE-----"
    )

    # The token is one-time: a replay is refused.
    replay = client.post(
        "/api/v1/mesh/ca/enroll",
        json={"node_id": NODE_ID, "csr": csr_pem},
        headers=headers,
    )
    assert replay.status_code == 401
    assert replay.json()["detail"]["code"] == "mesh_enrollment_token_invalid"

    disabled = _client(tmp_path, None)
    assert disabled.get("/api/v1/mesh/ca").status_code == 404


def test_enrollment_requires_a_one_time_token_even_without_controller_auth(tmp_path):
    issuer = _issuer(tmp_path / "ca")
    client = _client(tmp_path, issuer)
    csr_pem, _ = _csr()

    rejected = client.post(
        "/api/v1/mesh/ca/enroll", json={"node_id": NODE_ID, "csr": csr_pem}
    )
    assert rejected.status_code == 401
    assert rejected.json()["detail"]["code"] == "mesh_enrollment_token_required"


def test_enrollment_token_is_bound_to_its_node_and_key(tmp_path):
    issuer = _issuer(tmp_path / "ca")
    client = _client(tmp_path, issuer)
    csr_a, _ = _csr("node-a")
    token_a = _provision(client, "node-a", csr_a)
    headers_a = {"Authorization": f"Bearer {token_a}"}

    # Cross-node body id is refused even though the CSR matches the token.
    cross_node = client.post(
        "/api/v1/mesh/ca/enroll",
        json={"node_id": "node-b", "csr": csr_a},
        headers=headers_a,
    )
    assert cross_node.status_code == 403
    assert (
        cross_node.json()["detail"]["code"]
        == "mesh_enrollment_token_node_mismatch"
    )

    # A different key with the same node id is refused and does not consume
    # the token (the key check precedes redemption).
    csr_a2, _ = _csr("node-a")
    wrong_key = client.post(
        "/api/v1/mesh/ca/enroll",
        json={"node_id": "node-a", "csr": csr_a2},
        headers=headers_a,
    )
    assert wrong_key.status_code == 403
    assert (
        wrong_key.json()["detail"]["code"]
        == "mesh_enrollment_token_key_mismatch"
    )

    accepted = client.post(
        "/api/v1/mesh/ca/enroll",
        json={"node_id": "node-a", "csr": csr_a},
        headers=headers_a,
    )
    assert accepted.status_code == 200


def test_expired_enrollment_token_is_rejected(tmp_path):
    from mesh_enrollment import MeshEnrollmentTokenStore

    issuer = _issuer(tmp_path / "ca")
    csr_pem, _ = _csr()
    from mesh_ca import csr_public_key_fingerprint

    store = MeshEnrollmentTokenStore(issuer.directory)
    token, _grant = store.issue(
        NODE_ID,
        csr_public_key_fingerprint(csr_pem),
        ttl_seconds=60,
        now=dt.datetime.now(dt.timezone.utc) - dt.timedelta(hours=1),
    )
    client = _client(tmp_path, issuer)
    response = client.post(
        "/api/v1/mesh/ca/enroll",
        json={"node_id": NODE_ID, "csr": csr_pem},
        headers={"Authorization": f"Bearer {token}"},
    )
    assert response.status_code == 401
    assert response.json()["detail"]["code"] == "mesh_enrollment_token_expired"


@pytest.mark.parametrize(
    "node_id", ["", "*", "a/b", "a b", "Node-A", "-node", "node-", "a" * 64]
)
def test_unsafe_node_ids_are_rejected(tmp_path, node_id):
    from mesh_ca import validate_node_id

    with pytest.raises(MeshCaError) as error:
        validate_node_id(node_id)
    assert error.value.code == "mesh_ca_node_id_invalid"

    issuer = _issuer(tmp_path / "ca")
    client = _client(tmp_path, issuer)
    csr_pem, _ = _csr()

    provision = client.post(
        "/api/v1/mesh/ca/enrollment-token",
        json={"node_id": node_id, "csr": csr_pem},
    )
    assert provision.status_code == 400
    assert provision.json()["detail"]["code"] == "mesh_ca_node_id_invalid"


def test_registration_rejects_an_unsafe_mesh_node_id(tmp_path):
    issuer = _issuer(tmp_path / "ca")
    client = _client(tmp_path, issuer)
    csr_pem, _ = _csr()

    response = client.post(
        "/api/v1/nodes/register",
        json=_payload(csr_pem) | {"mesh_node_id": "../escape"},
    )
    assert response.status_code == 422
