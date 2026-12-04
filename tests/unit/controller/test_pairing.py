# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Unit tests for pairing.py — MeshCA, certificate issuance, revocation."""
import hashlib
import json
import os
import stat
import sys
import time
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).parent.parent.parent.parent / "controller"))
pytestmark = pytest.mark.unit


@pytest.fixture
def mesh_ca(tmp_path):
    from pairing import MeshCA
    ca = MeshCA(registry_path=tmp_path / "mesh_registry.json")
    ca.initialise()
    return ca


def _seed(node_id: str) -> bytes:
    return hashlib.sha256(node_id.encode()).digest()


class TestMeshCA:
    def test_initialise_creates_ca_keypair(self, mesh_ca):
        assert mesh_ca.ca_public_key is not None
        assert len(mesh_ca.ca_public_key) == 32

    def test_initialise_creates_controller_keypair(self, mesh_ca):
        assert mesh_ca.controller_keypair is not None
        assert len(mesh_ca.controller_keypair.public_key) == 32

    def test_status_has_fingerprints(self, mesh_ca):
        status = mesh_ca.status()
        assert status.get("ca_fingerprint")
        assert status.get("controller_fingerprint")

    def test_initialise_is_idempotent(self, tmp_path):
        from pairing import MeshCA
        path = tmp_path / "mesh_registry.json"
        ca1 = MeshCA(registry_path=path)
        ca1.initialise()
        pubkey1 = ca1.ca_public_key

        ca2 = MeshCA(registry_path=path)
        ca2.initialise()
        # Reloading the same file must produce the same key
        assert ca2.ca_public_key == pubkey1


class TestNodeApproval:
    def test_approve_node_returns_cert(self, mesh_ca):
        node_id = "test-node._ozma._udp.local."
        cert = mesh_ca.approve_node(node_id, _seed(node_id), ["hid"])
        assert cert is not None

    def test_is_node_trusted_after_approve(self, mesh_ca):
        node_id = "trusted._ozma._udp.local."
        mesh_ca.approve_node(node_id, _seed(node_id), ["hid"])
        assert mesh_ca.is_node_trusted(node_id)

    def test_unknown_node_not_trusted(self, mesh_ca):
        assert not mesh_ca.is_node_trusted("stranger._ozma._udp.local.")

    def test_approve_multiple_nodes(self, mesh_ca):
        for i in range(3):
            nid = f"node-{i}._ozma._udp.local."
            mesh_ca.approve_node(nid, _seed(nid), ["hid"])
        nodes = mesh_ca.list_nodes()
        assert len(nodes) == 3

    def test_list_nodes_empty_initially(self, mesh_ca):
        assert mesh_ca.list_nodes() == []

    def test_node_cert_pubkey_retrievable(self, mesh_ca):
        node_id = "with-pubkey._ozma._udp.local."
        mesh_ca.approve_node(node_id, _seed(node_id), ["hid"])
        pubkey = mesh_ca.get_node_pubkey(node_id)
        assert pubkey is not None
        assert len(pubkey) == 32


class TestRevocation:
    def test_revoke_node(self, mesh_ca):
        node_id = "revoke-me._ozma._udp.local."
        mesh_ca.approve_node(node_id, _seed(node_id), ["hid"])
        assert mesh_ca.is_node_trusted(node_id)
        mesh_ca.revoke_node(node_id, "test revocation")
        assert not mesh_ca.is_node_trusted(node_id)

    def test_revoked_node_absent_from_list(self, mesh_ca):
        nid = "gone._ozma._udp.local."
        mesh_ca.approve_node(nid, _seed(nid), ["hid"])
        mesh_ca.revoke_node(nid)
        ids = [n["node_id"] for n in mesh_ca.list_nodes()]
        assert nid not in ids


class TestPairingChallenge:
    def test_create_challenge_returns_two_values(self, mesh_ca):
        nonce, payload = mesh_ca.create_challenge()
        assert isinstance(nonce, bytes)
        assert isinstance(payload, bytes)
        assert len(nonce) == 32
        assert len(payload) > 32   # nonce + CA key + controller cert

    def test_verify_pairing_response(self, mesh_ca):
        from transport import IdentityKeyPair
        nonce, _ = mesh_ca.create_challenge()
        node_kp = IdentityKeyPair.generate()
        # Node signs: nonce + node_pubkey + "I am a node"
        proof = node_kp.sign(nonce + node_kp.public_key + b"I am a node")
        assert mesh_ca.verify_pairing_response(nonce, node_kp.public_key, proof)

    def test_verify_pairing_wrong_proof(self, mesh_ca):
        from transport import IdentityKeyPair
        nonce, _ = mesh_ca.create_challenge()
        node_kp = IdentityKeyPair.generate()
        bad_proof = b"\x00" * 64
        assert not mesh_ca.verify_pairing_response(nonce, node_kp.public_key, bad_proof)


def _mode(path: Path) -> int:
    return stat.S_IMODE(path.stat().st_mode)


def _write_legacy_registry(path: Path, passphrase: str = ""):
    """Build a version-2 registry with plaintext or legacy passphrase CA keys."""
    from transport import IdentityKeyPair
    from pairing import NodeCertificate

    ca_kp = IdentityKeyPair.generate()
    ctrl_kp = IdentityKeyPair.generate()
    placeholder = NodeCertificate(
        node_id="controller", public_key=ctrl_kp.public_key,
        capabilities=["controller"], not_after=time.time() + 86400,
        signature=b"",
    )
    cert = NodeCertificate(
        node_id=placeholder.node_id, public_key=placeholder.public_key,
        capabilities=placeholder.capabilities, not_after=placeholder.not_after,
        signature=ca_kp.sign(placeholder.to_bytes()),
    )
    ca_data = {
        "generation": 1,
        "public_key": ca_kp.public_key.hex(),
    }
    if passphrase:
        import nacl.pwhash
        import nacl.secret
        import nacl.utils
        salt = os.urandom(16)
        key = nacl.pwhash.argon2id.kdf(
            32, passphrase.encode(), salt,
            opslimit=nacl.pwhash.argon2id.OPSLIMIT_MODERATE,
            memlimit=nacl.pwhash.argon2id.MEMLIMIT_MODERATE,
        )
        ca_data["private_key_encrypted"] = (
            salt + nacl.secret.SecretBox(key).encrypt(ca_kp.private_key)
        ).hex()
    else:
        ca_data["private_key"] = ca_kp.private_key.hex()
    data = {
        "version": 2,
        "mesh_ca": ca_data,
        "controller": {
            "public_key": ctrl_kp.public_key.hex(),
            "private_key": ctrl_kp.private_key.hex(),
            "certificate": cert.to_dict(),
        },
        "nodes": {},
        "revocations": [],
    }
    path.write_text(json.dumps(data))
    path.chmod(0o600)
    return ca_kp, ctrl_kp


class TestRegistryAtRest:
    def test_no_plaintext_private_keys(self, mesh_ca, tmp_path):
        path = tmp_path / "mesh_registry.json"
        data = json.loads(path.read_text())
        assert data["version"] == 3
        assert "private_key" not in data["mesh_ca"]
        assert "private_key" not in data["controller"]
        assert "private_key_encrypted" not in data["mesh_ca"]
        assert data["mesh_ca"]["private_key_enc"]["purpose"] == "mesh-ca"
        assert (
            data["controller"]["private_key_enc"]["purpose"]
            == "mesh-controller-id"
        )
        assert _mode(path) == 0o600
        assert _mode(tmp_path / "state" / "controller-master.key") == 0o600

    def test_creates_private_directory_0700(self, tmp_path):
        from pairing import MeshCA
        state_dir = tmp_path / "new-private-state"
        path = state_dir / "mesh_registry.json"
        MeshCA(registry_path=path).initialise()
        assert _mode(path) == 0o600
        assert _mode(state_dir) == 0o700

    def test_reload_preserves_both_identities(self, tmp_path):
        from pairing import MeshCA
        path = tmp_path / "mesh_registry.json"
        first = MeshCA(registry_path=path)
        first.initialise()
        second = MeshCA(registry_path=path)
        second.initialise()
        assert second.ca_public_key == first.ca_public_key
        assert (
            second.controller_keypair.public_key
            == first.controller_keypair.public_key
        )

    def test_wrong_master_key_rejected(self, tmp_path):
        from pairing import MeshCA
        from key_at_rest import KeyDecryptError
        path = tmp_path / "mesh_registry.json"
        MeshCA(registry_path=path).initialise()
        master = tmp_path / "state" / "controller-master.key"
        master.write_bytes(bytes(32))
        master.chmod(0o600)
        with pytest.raises(KeyDecryptError):
            MeshCA(registry_path=path).initialise()

    def test_missing_master_key_is_not_regenerated(self, tmp_path):
        from pairing import MeshCA
        from key_at_rest import MasterKeyUnavailableError
        path = tmp_path / "mesh_registry.json"
        MeshCA(registry_path=path).initialise()
        (tmp_path / "state" / "controller-master.key").unlink()
        with pytest.raises(MasterKeyUnavailableError):
            MeshCA(registry_path=path).initialise()
        assert not (tmp_path / "state" / "controller-master.key").exists()

    def test_tampered_mesh_ca_ciphertext_rejected(self, tmp_path):
        import base64
        from pairing import MeshCA
        from key_at_rest import KeyDecryptError
        path = tmp_path / "mesh_registry.json"
        MeshCA(registry_path=path).initialise()
        data = json.loads(path.read_text())
        ct = bytearray(base64.b64decode(
            data["mesh_ca"]["private_key_enc"]["ct"]
        ))
        ct[0] ^= 0x01
        data["mesh_ca"]["private_key_enc"]["ct"] = base64.b64encode(ct).decode()
        path.write_text(json.dumps(data))
        path.chmod(0o600)
        with pytest.raises(KeyDecryptError):
            MeshCA(registry_path=path).initialise()

    def test_plaintext_requires_confirmation_then_migrates(self, tmp_path):
        from pairing import MeshCA
        from key_at_rest import PlaintextKeyMigrationRequired
        path = tmp_path / "mesh_registry.json"
        ca_kp, ctrl_kp = _write_legacy_registry(path)
        with pytest.raises(PlaintextKeyMigrationRequired):
            MeshCA(registry_path=path).initialise()

        migrated = MeshCA(registry_path=path, allow_plaintext_migration=True)
        migrated.initialise()
        assert migrated.ca_public_key == ca_kp.public_key
        assert migrated.controller_keypair.public_key == ctrl_kp.public_key
        data = json.loads(path.read_text())
        assert "private_key" not in data["mesh_ca"]
        assert "private_key" not in data["controller"]

        # The migration is one-time: a later start needs no flag.
        reloaded = MeshCA(registry_path=path)
        reloaded.initialise()
        assert reloaded.ca_public_key == ca_kp.public_key

    def test_legacy_passphrase_ca_migrates(self, tmp_path):
        from pairing import MeshCA
        path = tmp_path / "mesh_registry.json"
        ca_kp, ctrl_kp = _write_legacy_registry(path, passphrase="legacy secret")
        migrated = MeshCA(registry_path=path, allow_plaintext_migration=True)
        migrated.initialise(passphrase="legacy secret")
        assert migrated.ca_public_key == ca_kp.public_key
        assert migrated.controller_keypair.public_key == ctrl_kp.public_key
        data = json.loads(path.read_text())
        assert "private_key_encrypted" not in data["mesh_ca"]
        assert data["mesh_ca"]["private_key_enc"]["purpose"] == "mesh-ca"

    def test_passphrase_master_key_round_trip(self, tmp_path, monkeypatch):
        from pairing import MeshCA
        from key_at_rest import KeyDecryptError
        passphrase = tmp_path / "passphrase"
        passphrase.write_bytes(b"a long operator passphrase")
        passphrase.chmod(0o600)
        monkeypatch.setenv("OZMA_CONTROLLER_KEY_PASSPHRASE_FILE", str(passphrase))

        path = tmp_path / "mesh_registry.json"
        first = MeshCA(registry_path=path)
        first.initialise()
        data = json.loads(path.read_text())
        assert data["mesh_ca"]["private_key_enc"]["kdf"] == "scrypt"
        assert not (tmp_path / "state" / "controller-master.key").exists()

        second = MeshCA(registry_path=path)
        second.initialise()
        assert second.ca_public_key == first.ca_public_key

        passphrase.write_bytes(b"the wrong operator passphrase")
        passphrase.chmod(0o600)
        with pytest.raises(KeyDecryptError):
            MeshCA(registry_path=path).initialise()
