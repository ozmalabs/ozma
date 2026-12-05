# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
Node pairing — establishes mutual trust between controller and nodes.

Implements the pairing protocol from 17-security-architecture.md (v2):

  1. Node discovered via mDNS (unpaired)
  2. Controller sends challenge (mesh CA pubkey + controller cert + nonce)
  3. Node signs challenge with its identity key
  4. Controller displays fingerprint for human approval
  5. On approval: mesh CA signs node's public key → node certificate
  6. Node stores certificate, now trusted in the mesh

Also supports:
  - Auto-pair on loopback (soft nodes on same host)
  - Node-to-node pairing (Ozma Link, no controller)

The mesh CA and controller identity private keys are separate and encrypted
at rest with AES-256-GCM under the controller master key (see
``key_at_rest``).  They are decrypted only in memory.  Legacy plaintext
registries require the explicit ``allow_plaintext_migration`` confirmation.
"""

from __future__ import annotations

import asyncio
import hashlib
import json
import logging
import os
import struct
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from key_at_rest import (
    CONTROLLER_IDENTITY_KEY_PURPOSE, MASTER_KEY_FILENAME, MESH_CA_KEY_PURPOSE,
    KeyAtRestError, MasterKey, PlaintextKeyMigrationRequired,
    decrypt_private_key, encrypt_private_key, ensure_private_dir, is_envelope,
    load_master_key, read_private_file, write_private_file,
)
from transport import IdentityKeyPair, EphemeralKeyPair

log = logging.getLogger("ozma.pairing")

REGISTRY_PATH = Path(__file__).parent / "mesh_registry.json"
REGISTRY_VERSION = 3
MAX_REGISTRY_BYTES = 16 * 1024 * 1024

# Try to import argon2 for CA key encryption
_HAS_NACL = False
try:
    import nacl.bindings
    import nacl.secret
    import nacl.pwhash
    import nacl.utils
    _HAS_NACL = True
except ImportError:
    pass


# ── Certificate ─────────────────────────────────────────────────────────────

@dataclass(frozen=True)
class NodeCertificate:
    """A node's identity signed by the mesh CA."""
    node_id: str
    public_key: bytes       # 32 bytes Ed25519
    capabilities: list[str]
    not_after: float        # Unix timestamp
    signature: bytes        # 64 bytes Ed25519 signature by mesh CA

    def to_bytes(self) -> bytes:
        """Serialise the certificate content (what was signed)."""
        cap_str = ",".join(self.capabilities)
        return (
            self.node_id.encode() + b"\x00"
            + self.public_key
            + cap_str.encode() + b"\x00"
            + struct.pack(">d", self.not_after)
        )

    def is_expired(self) -> bool:
        return time.time() > self.not_after

    def verify(self, ca_public_key: bytes) -> bool:
        """Verify this certificate was signed by the given CA."""
        return IdentityKeyPair.verify(self.to_bytes(), self.signature, ca_public_key)

    def to_dict(self) -> dict:
        return {
            "node_id": self.node_id,
            "public_key": self.public_key.hex(),
            "capabilities": self.capabilities,
            "not_after": self.not_after,
            "signature": self.signature.hex(),
        }

    @classmethod
    def from_dict(cls, d: dict) -> "NodeCertificate":
        return cls(
            node_id=d["node_id"],
            public_key=bytes.fromhex(d["public_key"]),
            capabilities=d.get("capabilities", []),
            not_after=d.get("not_after", 0),
            signature=bytes.fromhex(d["signature"]),
        )


# ── Mesh CA ─────────────────────────────────────────────────────────────────

class MeshCA:
    """
    The mesh certificate authority.

    Generates and stores the mesh CA keypair. Signs node certificates.
    The CA private key is encrypted at rest.
    """

    def __init__(self, registry_path: Path = REGISTRY_PATH, *,
                 master_key_file: Path | None = None,
                 allow_plaintext_migration: bool = False) -> None:
        self._registry_path = Path(registry_path)
        self._master_key_file = (
            Path(master_key_file) if master_key_file is not None else None
        )
        self._allow_plaintext_migration = bool(allow_plaintext_migration)
        self._master_key: MasterKey | None = None
        self._ca_keypair: IdentityKeyPair | None = None
        self._controller_keypair: IdentityKeyPair | None = None
        self._controller_cert: NodeCertificate | None = None
        self._nodes: dict[str, NodeCertificate] = {}
        self._revocations: list[dict] = []
        self._ca_generation: int = 1

    @property
    def ca_public_key(self) -> bytes | None:
        return self._ca_keypair.public_key if self._ca_keypair else None

    @property
    def controller_keypair(self) -> IdentityKeyPair | None:
        return self._controller_keypair

    @property
    def controller_cert(self) -> NodeCertificate | None:
        return self._controller_cert

    def initialise(self, passphrase: str = "") -> None:
        """
        Load or create the mesh CA and controller identity.

        If no registry exists, generates new keypairs and the controller master
        key (if none is configured or present).
        If registry exists, loads and decrypts with the master key.  *passphrase*
        is accepted only to read registries written by the legacy Argon2id
        SecretBox format; new writes always use the controller master key.
        """
        if self._registry_path.exists():
            self._load(passphrase)
        else:
            self._master_key = load_master_key(
                self._default_master_key_path(), create_if_missing=True,
            )
            self._create()

    def _default_master_key_path(self) -> Path:
        if self._master_key_file is not None:
            return self._master_key_file
        return self._registry_path.parent / "state" / MASTER_KEY_FILENAME

    def _create(self) -> None:
        """Generate new mesh CA + controller identity."""
        if self._master_key is None:
            self._master_key = load_master_key(
                self._default_master_key_path(), create_if_missing=True,
            )
        log.info("Generating new mesh CA keypair...")
        self._ca_keypair = IdentityKeyPair.generate()
        self._controller_keypair = IdentityKeyPair.generate()
        self._ca_generation = 1

        # Self-sign controller certificate
        self._controller_cert = self._sign_certificate(
            node_id="controller",
            public_key=self._controller_keypair.public_key,
            capabilities=["controller"],
        )

        self._save()
        log.info("Mesh CA created. Fingerprint: %s",
                 IdentityKeyPair(self._ca_keypair.public_key, b"").fingerprint()
                 if self._ca_keypair else "?")

    def _load(self, passphrase: str) -> None:
        """Load registry from disk, decrypting private keys in memory only."""
        data = json.loads(read_private_file(
            self._registry_path, max_bytes=MAX_REGISTRY_BYTES,
        ))
        if not isinstance(data, dict):
            raise KeyAtRestError("mesh registry is not a JSON object")

        migrated_legacy = False
        needs_master = False
        ca_data = data.get("mesh_ca", {})
        ctrl = data.get("controller", {})
        if is_envelope(ca_data.get("private_key_enc")):
            needs_master = True
        if is_envelope(ctrl.get("private_key_enc")):
            needs_master = True
        if needs_master:
            # Existing encrypted keys must never trigger master-key generation:
            # a missing key is a typed error, not a silent re-key.
            self._master_key = load_master_key(
                self._default_master_key_path(), create_if_missing=False,
            )

        ca_pub_hex = ca_data.get("public_key", "")
        ca_envelope = ca_data.get("private_key_enc")
        ca_legacy_enc = ca_data.get("private_key_encrypted", "")
        ca_legacy_plain = ca_data.get("private_key", "")
        if ca_envelope and not is_envelope(ca_envelope):
            raise KeyAtRestError("mesh CA key envelope is unrecognised or corrupt")

        if ca_pub_hex and (ca_envelope or ca_legacy_enc or ca_legacy_plain):
            ca_pub = _hex_key(ca_pub_hex, "mesh CA public key")
            if is_envelope(ca_envelope):
                ca_priv = decrypt_private_key(
                    ca_envelope, MESH_CA_KEY_PURPOSE, self._master(),
                )
            elif ca_legacy_enc:
                if not passphrase:
                    raise KeyAtRestError(
                        "mesh CA key uses the legacy passphrase format; pass the "
                        "passphrase once to migrate it to the controller master key"
                    )
                ca_priv = _decrypt_legacy_ca(ca_legacy_enc, passphrase)
                migrated_legacy = True
            elif ca_legacy_plain:
                self._require_plaintext_migration("mesh CA private key")
                ca_priv = _hex_key(ca_legacy_plain, "mesh CA private key")
                migrated_legacy = True
            else:
                ca_priv = b""
            if ca_priv:
                self._ca_keypair = _keypair_from_private(ca_priv, ca_pub, "mesh CA")

        # Controller identity
        ctrl_pub_hex = ctrl.get("public_key", "")
        ctrl_envelope = ctrl.get("private_key_enc")
        ctrl_legacy_plain = ctrl.get("private_key", "")
        if ctrl_envelope and not is_envelope(ctrl_envelope):
            raise KeyAtRestError("controller identity key envelope is unrecognised or corrupt")
        if ctrl_pub_hex and (ctrl_envelope or ctrl_legacy_plain):
            ctrl_pub = _hex_key(ctrl_pub_hex, "controller public key")
            if is_envelope(ctrl_envelope):
                ctrl_priv = decrypt_private_key(
                    ctrl_envelope, CONTROLLER_IDENTITY_KEY_PURPOSE, self._master(),
                )
            else:
                self._require_plaintext_migration("controller identity private key")
                ctrl_priv = _hex_key(ctrl_legacy_plain, "controller private key")
                migrated_legacy = True
            self._controller_keypair = _keypair_from_private(
                ctrl_priv, ctrl_pub, "controller identity",
            )
        if ctrl.get("certificate"):
            self._controller_cert = NodeCertificate.from_dict(ctrl["certificate"])

        # Node certificates
        for node_id, node_data in data.get("nodes", {}).items():
            if node_data.get("certificate"):
                self._nodes[node_id] = NodeCertificate.from_dict(node_data["certificate"])

        self._revocations = data.get("revocations", [])
        self._ca_generation = data.get("mesh_ca", {}).get("generation", 1)

        if migrated_legacy:
            # Re-encrypt every private key under the master key and drop the
            # legacy fields.  This is a one-time, operator-confirmed migration.
            if self._master_key is None:
                self._master_key = load_master_key(
                    self._default_master_key_path(), create_if_missing=True,
                )
            self._save()
            log.warning(
                "Migrated mesh registry %s to AES-256-GCM at-rest encryption; "
                "legacy plaintext/passphrase fields removed",
                self._registry_path,
            )

        log.info("Mesh registry loaded: %d nodes, %d revocations",
                 len(self._nodes), len(self._revocations))

    def _master(self) -> MasterKey:
        if self._master_key is None:
            raise KeyAtRestError("controller master key is not loaded")
        return self._master_key

    def _require_plaintext_migration(self, what: str) -> None:
        if self._allow_plaintext_migration:
            log.warning(
                "Migrating plaintext %s from %s (operator-confirmed)",
                what, self._registry_path,
            )
            return
        raise PlaintextKeyMigrationRequired(
            f"{self._registry_path} contains a plaintext {what}; back up the "
            "registry, then restart with OZMA_CONTROLLER_ALLOW_PLAINTEXT_KEY_MIGRATION=1 "
            "to encrypt it under the controller master key"
        )

    def _save(self) -> None:
        """Persist the registry with every private key AES-256-GCM encrypted."""
        master = self._master()
        ca_data: dict[str, Any] = {"generation": self._ca_generation}
        if self._ca_keypair:
            ca_data["public_key"] = self._ca_keypair.public_key.hex()
            ca_data["private_key_enc"] = encrypt_private_key(
                self._ca_keypair.private_key, MESH_CA_KEY_PURPOSE, master,
            )

            fp = hashlib.sha256(self._ca_keypair.public_key).hexdigest()
            ca_data["fingerprint"] = " ".join(fp[i:i+4].upper() for i in range(0, 32, 4))

        ctrl_data: dict[str, Any] = {}
        if self._controller_keypair:
            ctrl_data["public_key"] = self._controller_keypair.public_key.hex()
            ctrl_data["private_key_enc"] = encrypt_private_key(
                self._controller_keypair.private_key,
                CONTROLLER_IDENTITY_KEY_PURPOSE,
                master,
            )
        if self._controller_cert:
            ctrl_data["certificate"] = self._controller_cert.to_dict()

        nodes_data = {}
        for node_id, cert in self._nodes.items():
            nodes_data[node_id] = {"certificate": cert.to_dict()}

        data = {
            "version": REGISTRY_VERSION,
            "mesh_ca": ca_data,
            "controller": ctrl_data,
            "nodes": nodes_data,
            "revocations": self._revocations,
        }
        ensure_private_dir(self._registry_path.parent, tighten=True)
        write_private_file(
            self._registry_path,
            json.dumps(data, indent=2).encode("utf-8"),
        )

    # ── Certificate signing ─────────────────────────────────────────────────

    def _sign_certificate(
        self,
        node_id: str,
        public_key: bytes,
        capabilities: list[str],
        validity_days: int = 365,
    ) -> NodeCertificate:
        """Sign a node certificate with the mesh CA."""
        if not self._ca_keypair:
            raise RuntimeError("Mesh CA not initialised")

        not_after = time.time() + (validity_days * 86400)
        cert = NodeCertificate(
            node_id=node_id,
            public_key=public_key,
            capabilities=capabilities,
            not_after=not_after,
            signature=b"",  # placeholder
        )
        # Sign the certificate content
        sig = self._ca_keypair.sign(cert.to_bytes())
        return NodeCertificate(
            node_id=node_id,
            public_key=public_key,
            capabilities=capabilities,
            not_after=not_after,
            signature=sig,
        )

    # ── Pairing flow ────────────────────────────────────────────────────────

    def create_challenge(self) -> tuple[bytes, bytes]:
        """
        Create a pairing challenge for a new node.

        Returns: (challenge_nonce, challenge_payload)
        The payload contains: mesh_ca_pubkey + controller_cert + nonce
        """
        nonce = os.urandom(32)
        payload = b""
        if self._ca_keypair:
            payload += self._ca_keypair.public_key
        if self._controller_cert:
            cert_bytes = json.dumps(self._controller_cert.to_dict()).encode()
            payload += struct.pack(">H", len(cert_bytes)) + cert_bytes
        payload += nonce
        return nonce, payload

    def verify_pairing_response(
        self,
        challenge_nonce: bytes,
        node_pubkey: bytes,
        proof: bytes,
    ) -> bool:
        """Verify a node's pairing response (signed challenge)."""
        expected_message = challenge_nonce + node_pubkey + b"I am a node"
        return IdentityKeyPair.verify(expected_message, proof, node_pubkey)

    def approve_node(
        self,
        node_id: str,
        node_pubkey: bytes,
        capabilities: list[str],
        passphrase: str = "",
    ) -> NodeCertificate | None:
        """
        Approve a node and issue its certificate.

        Called after human verification of the fingerprint.
        """
        if not self._ca_keypair:
            return None

        if passphrase:
            log.warning("approve_node(passphrase=...) is deprecated and ignored; "
                        "mesh keys are encrypted under the controller master key")
        cert = self._sign_certificate(node_id, node_pubkey, capabilities)
        self._nodes[node_id] = cert
        self._save()
        log.info("Node approved: %s (fingerprint: %s)",
                 node_id,
                 IdentityKeyPair(node_pubkey, b"").fingerprint())
        return cert

    def is_node_trusted(self, node_id: str) -> bool:
        """Check if a node has a valid, non-expired, non-revoked certificate."""
        cert = self._nodes.get(node_id)
        if not cert:
            return False
        if cert.is_expired():
            return False
        if any(r["node_id"] == node_id for r in self._revocations):
            return False
        if not self._ca_keypair:
            return False
        return cert.verify(self._ca_keypair.public_key)

    def get_node_cert(self, node_id: str) -> NodeCertificate | None:
        return self._nodes.get(node_id)

    def get_node_pubkey(self, node_id: str) -> bytes | None:
        cert = self._nodes.get(node_id)
        return cert.public_key if cert else None

    def revoke_node(self, node_id: str, reason: str = "", passphrase: str = "") -> bool:
        """Revoke a node's certificate."""
        if node_id not in self._nodes:
            return False
        self._revocations.append({
            "node_id": node_id,
            "revoked_at": time.time(),
            "reason": reason,
        })
        del self._nodes[node_id]
        if passphrase:
            log.warning("revoke_node(passphrase=...) is deprecated and ignored; "
                        "mesh keys are encrypted under the controller master key")
        self._save()
        log.info("Node revoked: %s (%s)", node_id, reason)
        return True

    def renew_node(self, node_id: str, passphrase: str = "") -> NodeCertificate | None:
        """Renew an existing node's certificate (extend expiry)."""
        cert = self._nodes.get(node_id)
        if not cert or not self._ca_keypair:
            return None
        new_cert = self._sign_certificate(
            node_id, cert.public_key, cert.capabilities,
        )
        self._nodes[node_id] = new_cert
        if passphrase:
            log.warning("renew_node(passphrase=...) is deprecated and ignored; "
                        "mesh keys are encrypted under the controller master key")
        self._save()
        return new_cert

    # ── Auto-pair (loopback only) ───────────────────────────────────────────

    def auto_pair_loopback(
        self,
        node_id: str,
        node_pubkey: bytes,
        capabilities: list[str],
        remote_addr: str,
    ) -> NodeCertificate | None:
        """
        Auto-pair a node on loopback (127.0.0.0/8).

        Only for soft nodes on the same host as the controller.
        """
        if not remote_addr.startswith("127."):
            log.warning("Auto-pair rejected: %s is not loopback (%s)", node_id, remote_addr)
            return None
        return self.approve_node(node_id, node_pubkey, capabilities)

    # ── Status ──────────────────────────────────────────────────────────────

    def list_nodes(self) -> list[dict]:
        result = []
        for node_id, cert in self._nodes.items():
            revoked = any(r["node_id"] == node_id for r in self._revocations)
            result.append({
                "node_id": node_id,
                "fingerprint": IdentityKeyPair(cert.public_key, b"").fingerprint(),
                "capabilities": cert.capabilities,
                "expires": cert.not_after,
                "expired": cert.is_expired(),
                "revoked": revoked,
            })
        return result

    def status(self) -> dict:
        return {
            "ca_fingerprint": (
                IdentityKeyPair(self._ca_keypair.public_key, b"").fingerprint()
                if self._ca_keypair else None
            ),
            "ca_generation": self._ca_generation,
            "controller_fingerprint": (
                IdentityKeyPair(self._controller_keypair.public_key, b"").fingerprint()
                if self._controller_keypair else None
            ),
            "paired_nodes": len(self._nodes),
            "revoked_nodes": len(self._revocations),
        }


# ── Key decoding helpers ────────────────────────────────────────────────────

def _hex_key(value: Any, what: str) -> bytes:
    if not isinstance(value, str) or not value:
        raise KeyAtRestError(f"{what} is missing or not a hex string")
    try:
        return bytes.fromhex(value)
    except ValueError as exc:
        raise KeyAtRestError(f"{what} is not valid hex") from exc


def _keypair_from_private(private_key: bytes, public_key: bytes,
                          what: str) -> IdentityKeyPair:
    if len(private_key) != 64:
        raise KeyAtRestError(
            f"{what} private key must be 64 bytes, got {len(private_key)}"
        )
    keypair = IdentityKeyPair.from_private_bytes(private_key)
    if keypair.public_key != public_key:
        raise KeyAtRestError(f"{what} public and private keys do not match")
    return keypair


def _decrypt_legacy_ca(encrypted_hex: str, passphrase: str) -> bytes:
    """Decrypt the legacy Argon2id + SecretBox CA format (salt || box)."""
    if not _HAS_NACL:
        raise KeyAtRestError("PyNaCl is required to read the legacy mesh CA key")
    try:
        encrypted = bytes.fromhex(encrypted_hex)
    except ValueError as exc:
        raise KeyAtRestError("legacy mesh CA key is not valid hex") from exc
    if len(encrypted) < 16 + 16:
        raise KeyAtRestError("legacy mesh CA ciphertext is truncated")
    salt = encrypted[:16]
    try:
        key = nacl.pwhash.argon2id.kdf(
            32, passphrase.encode(),
            salt,
            opslimit=nacl.pwhash.argon2id.OPSLIMIT_MODERATE,
            memlimit=nacl.pwhash.argon2id.MEMLIMIT_MODERATE,
        )
        return nacl.secret.SecretBox(key).decrypt(encrypted[16:])
    except Exception as exc:
        raise KeyAtRestError(
            "could not decrypt legacy mesh CA key (wrong passphrase or tampered file)"
        ) from exc
