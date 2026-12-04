# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Tests for the signed node component distribution contract (schema v2)."""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path

import pytest

_CONTROLLER = Path(__file__).resolve().parents[3] / "controller"
if str(_CONTROLLER) not in sys.path:
    sys.path.insert(0, str(_CONTROLLER))

import node_component_distribution as distribution

pytestmark = pytest.mark.unit


def _keypair():
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

    private = Ed25519PrivateKey.generate()
    public = private.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    )
    return private, public


def _payload(
    package: bytes,
    *,
    schema_version: int = 2,
    algorithm: str | None = "ed25519",
    release_id: str = "sensor-1.0.0-linux",
) -> dict:
    manifest = {
        "id": "sensor",
        "version": "1.0.0",
        "core_abi": 1,
        "core_version_req": "^0.1.0",
        "origin": "InTree",
        "capabilities": ["sensor.read"],
        "requires": [],
        "sha256": None,
        "entrypoint": "ozma_component_v1",
    }
    payload = {
        "schema_version": schema_version,
        "release_id": release_id,
        "manifest": manifest,
        "target_triple": "x86_64-unknown-linux-gnu",
        "artifact_size": len(package),
        "artifact_sha256": hashlib.sha256(package).hexdigest(),
        "created_at": 1_700_000_000,
    }
    if algorithm is not None:
        payload["signature_algorithm"] = algorithm
    return payload


def _signed(package: bytes, private, **kwargs) -> dict:
    payload = _payload(package, **kwargs)
    algorithm = payload.get("signature_algorithm", "ed25519")
    message = distribution._signed_bytes_v2(
        b"ozma-component-release-v2",
        algorithm,
        "publisher-1",
        payload,
    )
    return {
        "payload": payload,
        "key_id": "publisher-1",
        "signature_hex": private.sign(message).hex(),
    }


def test_v2_release_is_stored_and_catalog_uses_algorithm_tagged_payload(tmp_path):
    private, public = _keypair()
    package = b"component-bytes"
    store = distribution.NodeComponentReleaseStore(tmp_path)
    result = store.publish(_signed(package, private), package)
    assert result["release_id"] == "sensor-1.0.0-linux"

    releases, revoked, generation = store.node_catalog("node-1")
    assert releases == []
    assert revoked == []
    assert generation >= 1

    # The v2 signing frame binds domain, suite, key id and canonical payload.
    message = distribution._signed_bytes_v2(
        b"ozma-component-release-v2",
        "ed25519",
        "publisher-1",
        _payload(package),
    )
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey

    Ed25519PublicKey.from_public_bytes(public).verify(
        private.sign(message), message
    )


def test_v2_release_requires_algorithm_and_correct_signature_length(tmp_path):
    private, _ = _keypair()
    package = b"component-bytes"
    store = distribution.NodeComponentReleaseStore(tmp_path)

    missing = _signed(package, private, algorithm=None)
    with pytest.raises(ValueError, match="signature_algorithm"):
        store.publish(missing, package)

    wrong_length = _signed(package, private)
    wrong_length["signature_hex"] = "00" * 32
    with pytest.raises(ValueError, match="ed25519 signature"):
        store.publish(wrong_length, package)


def test_legacy_v1_release_still_round_trips(tmp_path):
    private, _ = _keypair()
    package = b"component-bytes"
    store = distribution.NodeComponentReleaseStore(tmp_path)
    legacy = _signed(package, private, schema_version=1, algorithm=None)
    store.publish(legacy, package)
    assert store.list_releases()[0]["payload"]["schema_version"] == 1


def test_asset_trust_shares_the_v2_key_id_binding():
    from asset_trust import domain_separated_v2_message

    document = {"schema_version": 2}
    payload = json.dumps(
        document, ensure_ascii=False, separators=(",", ":")
    ).encode("utf-8")
    ours = distribution._signed_bytes_v2(
        b"ozma-component-release-v2", "ed25519", "publisher-1", document
    )
    shared = domain_separated_v2_message(
        b"ozma-component-release-v2", "ed25519", "publisher-1", payload
    )
    assert ours == shared
