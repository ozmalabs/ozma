# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Persistent mesh-CA revocation store and signed feed helpers.

The controller issues leaf certificates from :mod:`mesh_ca`; this module keeps
the state needed to revoke them:

* a *revocation list* keyed by leaf SHA-256 fingerprint (the canonical key) with
  the leaf serial and a human-readable reason;
* an *issuance ledger* mapping node ids to the leaves issued for them, so an
  operator can revoke a node without copying its fingerprint;
* canonical feed serialisation. The controller signs the canonical body with
  the mesh CA key; nodes verify it against the CA certificate they already
  trust. The feed is intentionally transport-independent JSON so Connect can
  serve the same document from its own mesh CA.

The store file (``mesh-revocations.json``, mode ``0600``) lives beside the CA
state directory. Serial numbers are lowercase hex without a ``0x`` prefix;
fingerprints are lowercase hex SHA-256 over the DER certificate. No private key
material or CSR content is ever written here.
"""

from __future__ import annotations

import base64
import datetime as _dt
import hashlib
import hmac
import json
import os
import tempfile
import threading
from dataclasses import dataclass
from pathlib import Path
from typing import Any

STORE_VERSION = 1
REVOCATIONS_FILE = "mesh-revocations.json"
FEED_VERSION = 1
DEFAULT_FEED_TTL_SECONDS = 300
MAX_FEED_TTL_SECONDS = 3600
MAX_REASON_BYTES = 512


class MeshRevocationError(ValueError):
    """Typed revocation store/feed failure."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code


def _format_timestamp(value: _dt.datetime) -> str:
    return value.astimezone(_dt.timezone.utc).replace(microsecond=0).isoformat().replace(
        "+00:00", "Z"
    )


def parse_timestamp(value: str) -> _dt.datetime:
    text = (value or "").strip()
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        parsed = _dt.datetime.fromisoformat(text)
    except ValueError as error:
        raise MeshRevocationError(
            "mesh_revocation_feed_invalid", "feed timestamp is not RFC 3339"
        ) from error
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=_dt.timezone.utc)
    return parsed.astimezone(_dt.timezone.utc)


def normalise_fingerprint(value: str) -> str:
    """Validate and normalise a leaf SHA-256 fingerprint."""
    text = (value or "").strip().lower()
    if text.startswith("sha256:"):
        text = text[7:]
    if len(text) != 64 or any(char not in "0123456789abcdef" for char in text):
        raise MeshRevocationError(
            "mesh_revocation_fingerprint_invalid",
            "certificate fingerprint must be 64 lowercase hex characters",
        )
    return text


def normalise_serial(value: int | str) -> str:
    """Validate and normalise a certificate serial to lowercase hex."""
    if isinstance(value, bool):
        raise MeshRevocationError(
            "mesh_revocation_serial_invalid", "certificate serial must be an integer"
        )
    if isinstance(value, int):
        if value < 0:
            raise MeshRevocationError(
                "mesh_revocation_serial_invalid", "certificate serial must be non-negative"
            )
        return format(value, "x")
    text = (value or "").strip().lower()
    if text.startswith("0x"):
        text = text[2:]
    if not text or any(char not in "0123456789abcdef" for char in text):
        raise MeshRevocationError(
            "mesh_revocation_serial_invalid",
            "certificate serial must be hexadecimal",
        )
    return text.lstrip("0") or "0"


@dataclass(frozen=True)
class RevocationEntry:
    fingerprint: str
    serial: str
    reason: str
    revoked_at: _dt.datetime

    def to_dict(self) -> dict[str, str]:
        return {
            "fingerprint": self.fingerprint,
            "serial": self.serial,
            "reason": self.reason,
            "revoked_at": _format_timestamp(self.revoked_at),
        }

    def to_feed_dict(self) -> dict[str, str]:
        """Feed entries omit the local audit timestamp so re-signing a feed
        does not change the canonical body unless the revocation set changed."""
        return {
            "fingerprint": self.fingerprint,
            "serial": self.serial,
            "reason": self.reason,
        }


@dataclass(frozen=True)
class IssuedLeaf:
    node_id: str
    fingerprint: str
    serial: str
    issued_at: _dt.datetime
    expires_at: _dt.datetime

    def to_dict(self) -> dict[str, str]:
        return {
            "node_id": self.node_id,
            "fingerprint": self.fingerprint,
            "serial": self.serial,
            "issued_at": _format_timestamp(self.issued_at),
            "expires_at": _format_timestamp(self.expires_at),
        }


class MeshRevocationStore:
    """JSON-backed revocation list and issuance ledger."""

    def __init__(self, directory: str | os.PathLike[str]) -> None:
        self._directory = Path(directory).expanduser()
        self._path = self._directory / REVOCATIONS_FILE
        self._lock = threading.RLock()
        self._revoked: dict[str, RevocationEntry] = {}
        self._issued: dict[str, list[IssuedLeaf]] = {}
        self._load()

    @property
    def path(self) -> Path:
        return self._path

    # ── persistence ─────────────────────────────────────────────────────────

    def _load(self) -> None:
        try:
            raw = self._path.read_text()
        except FileNotFoundError:
            return
        except OSError as error:
            raise MeshRevocationError(
                "mesh_revocation_io", f"read mesh revocation store: {error}"
            ) from error
        try:
            data = json.loads(raw)
        except json.JSONDecodeError:
            # A corrupt revocation store must not silently un-revoke nodes.
            raise MeshRevocationError(
                "mesh_revocation_invalid",
                f"mesh revocation store {self._path.name} is not valid JSON",
            ) from None
        revoked = data.get("revoked") if isinstance(data, dict) else None
        issued = data.get("issued") if isinstance(data, dict) else None
        if not isinstance(data, dict):
            raise MeshRevocationError(
                "mesh_revocation_invalid",
                f"mesh revocation store {self._path.name} is not a JSON object",
            )
        if revoked is not None and not isinstance(revoked, list):
            raise MeshRevocationError(
                "mesh_revocation_invalid",
                f"mesh revocation store {self._path.name} has a malformed revoked list",
            )
        if issued is not None and not isinstance(issued, dict):
            raise MeshRevocationError(
                "mesh_revocation_invalid",
                f"mesh revocation store {self._path.name} has a malformed issued ledger",
            )
        loaded: dict[str, RevocationEntry] = {}
        for entry in revoked or []:
            # Fail closed: a malformed revocation entry must never be silently
            # skipped, because skipping can un-revoke a compromised leaf.
            if not isinstance(entry, dict):
                raise MeshRevocationError(
                    "mesh_revocation_invalid",
                    f"mesh revocation store {self._path.name} has a non-object entry",
                )
            try:
                fingerprint = normalise_fingerprint(str(entry.get("fingerprint", "")))
                serial = normalise_serial(entry.get("serial", 0))
                revoked_at = parse_timestamp(str(entry.get("revoked_at", "")))
            except MeshRevocationError as error:
                raise MeshRevocationError(
                    "mesh_revocation_invalid",
                    f"mesh revocation store {self._path.name} has an invalid entry: {error}",
                ) from error
            reason_value = entry.get("reason", "")
            if reason_value is None:
                reason_value = ""
            if not isinstance(reason_value, str):
                raise MeshRevocationError(
                    "mesh_revocation_invalid",
                    f"mesh revocation store {self._path.name} has a non-string reason",
                )
            reason = reason_value[:MAX_REASON_BYTES]
            loaded[fingerprint] = RevocationEntry(
                fingerprint=fingerprint,
                serial=serial,
                reason=reason,
                revoked_at=revoked_at,
            )
        loaded_issued: dict[str, list[IssuedLeaf]] = {}
        for node_id, entries in (issued or {}).items():
            if not isinstance(node_id, str) or not isinstance(entries, list):
                raise MeshRevocationError(
                    "mesh_revocation_invalid",
                    f"mesh revocation store {self._path.name} has a malformed issuance entry",
                )
            leaves: list[IssuedLeaf] = []
            for entry in entries:
                if not isinstance(entry, dict):
                    raise MeshRevocationError(
                        "mesh_revocation_invalid",
                        f"mesh revocation store {self._path.name} has a non-object issuance entry",
                    )
                try:
                    leaves.append(
                        IssuedLeaf(
                            node_id=node_id,
                            fingerprint=normalise_fingerprint(
                                str(entry.get("fingerprint", ""))
                            ),
                            serial=normalise_serial(entry.get("serial", 0)),
                            issued_at=parse_timestamp(str(entry.get("issued_at", ""))),
                            expires_at=parse_timestamp(str(entry.get("expires_at", ""))),
                        )
                    )
                except MeshRevocationError as error:
                    raise MeshRevocationError(
                        "mesh_revocation_invalid",
                        f"mesh revocation store {self._path.name} has an invalid issuance entry: {error}",
                    ) from error
            if leaves:
                leaves.sort(key=lambda leaf: leaf.issued_at)
                loaded_issued[node_id] = leaves[-20:]
        self._revoked = loaded
        self._issued = loaded_issued

    def _save(self) -> None:
        payload = {
            "version": STORE_VERSION,
            "revoked": [
                self._revoked[key].to_dict() for key in sorted(self._revoked)
            ],
            "issued": {
                node_id: [leaf.to_dict() for leaf in leaves]
                for node_id, leaves in sorted(self._issued.items())
            },
        }
        try:
            self._directory.mkdir(parents=True, exist_ok=True, mode=0o700)
            descriptor, temporary = tempfile.mkstemp(
                prefix=f".{self._path.name}.", dir=str(self._directory)
            )
            try:
                os.fchmod(descriptor, 0o600)
                with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
                    json.dump(payload, handle, indent=2, sort_keys=True)
                    handle.write("\n")
                    handle.flush()
                    os.fsync(handle.fileno())
                os.replace(temporary, self._path)
                os.chmod(self._path, 0o600)
            except BaseException:
                try:
                    os.unlink(temporary)
                except OSError:
                    pass
                raise
        except OSError as error:
            raise MeshRevocationError(
                "mesh_revocation_io", f"write mesh revocation store: {error}"
            ) from error

    # ── issuance ledger ─────────────────────────────────────────────────────

    def record_issued(
        self,
        node_id: str,
        fingerprint: str,
        serial: int | str,
        expires_at: _dt.datetime,
        *,
        issued_at: _dt.datetime | None = None,
    ) -> IssuedLeaf:
        node_id = (node_id or "").strip()
        if not node_id:
            raise MeshRevocationError(
                "mesh_revocation_node_invalid", "node id must not be empty"
            )
        leaf = IssuedLeaf(
            node_id=node_id,
            fingerprint=normalise_fingerprint(fingerprint),
            serial=normalise_serial(serial),
            issued_at=issued_at or _dt.datetime.now(_dt.timezone.utc),
            expires_at=expires_at.astimezone(_dt.timezone.utc),
        )
        with self._lock:
            leaves = [item for item in self._issued.get(node_id, []) if item.fingerprint != leaf.fingerprint]
            leaves.append(leaf)
            leaves.sort(key=lambda item: item.issued_at)
            self._issued[node_id] = leaves[-20:]
            # A re-issued leaf is not revoked.
            self._revoked.pop(leaf.fingerprint, None)
            self._save()
        return leaf

    def latest_issued(self, node_id: str) -> IssuedLeaf | None:
        with self._lock:
            leaves = self._issued.get(node_id) or []
            return leaves[-1] if leaves else None

    def issued_for(self, node_id: str) -> list[IssuedLeaf]:
        with self._lock:
            return list(self._issued.get(node_id) or [])

    # ── revocation list ─────────────────────────────────────────────────────

    def revoke(
        self,
        fingerprint: str,
        serial: int | str | None = None,
        reason: str = "",
    ) -> RevocationEntry:
        fingerprint = normalise_fingerprint(fingerprint)
        if serial is None:
            # Prefer the ledger serial when the fingerprint is known.
            match = next(
                (
                    leaf
                    for leaves in self._issued.values()
                    for leaf in leaves
                    if leaf.fingerprint == fingerprint
                ),
                None,
            )
            serial = match.serial if match else "0"
        reason = (reason or "").strip()[:MAX_REASON_BYTES]
        entry = RevocationEntry(
            fingerprint=fingerprint,
            serial=normalise_serial(serial),
            reason=reason,
            revoked_at=_dt.datetime.now(_dt.timezone.utc),
        )
        with self._lock:
            self._revoked[fingerprint] = entry
            self._save()
        return entry

    def unrevoke(self, fingerprint: str) -> bool:
        fingerprint = normalise_fingerprint(fingerprint)
        with self._lock:
            if fingerprint not in self._revoked:
                return False
            del self._revoked[fingerprint]
            self._save()
            return True

    def entries(self) -> list[RevocationEntry]:
        with self._lock:
            return [self._revoked[key] for key in sorted(self._revoked)]

    def is_revoked(self, fingerprint: str, serial: int | str | None = None) -> bool:
        fingerprint = normalise_fingerprint(fingerprint)
        normalised_serial = None if serial is None else normalise_serial(serial)
        with self._lock:
            if fingerprint in self._revoked:
                return True
            if normalised_serial is not None:
                return any(
                    hmac.compare_digest(entry.serial, normalised_serial)
                    for entry in self._revoked.values()
                )
            return False

    def reload(self) -> None:
        with self._lock:
            previous_revoked = self._revoked
            previous_issued = self._issued
            self._revoked = {}
            self._issued = {}
            try:
                self._load()
            except BaseException:
                self._revoked = previous_revoked
                self._issued = previous_issued
                raise


def canonical_revocation_body(
    *,
    issued_at: str,
    expires_at: str,
    key_id: str,
    entries: list[dict[str, str]],
) -> bytes:
    """Canonical signed payload shared by the controller and node verifiers.

    The body is compact UTF-8 JSON with sorted keys. Revocations are sorted by
    ``(serial, fingerprint)`` so two builds of the same set produce identical
    bytes. Nodes verify the signature over exactly these bytes.
    """
    revoked = sorted(
        (
            {
                "fingerprint": normalise_fingerprint(str(entry.get("fingerprint", ""))),
                "serial": normalise_serial(entry.get("serial", 0)),
                "reason": str(entry.get("reason", "") or "")[:MAX_REASON_BYTES],
            }
            for entry in entries
        ),
        key=lambda entry: (entry["serial"], entry["fingerprint"]),
    )
    body = {
        "version": FEED_VERSION,
        "issued_at": issued_at,
        "expires_at": expires_at,
        "key_id": normalise_fingerprint(key_id),
        "revoked": revoked,
    }
    return json.dumps(body, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode(
        "utf-8"
    )


def content_hash(payload: bytes) -> str:
    return hashlib.sha256(payload).hexdigest()


def signature_entry(
    *,
    issued_at: str,
    expires_at: str,
    key_id: str,
    entries: list[dict[str, str]],
    signature: bytes,
) -> dict[str, str]:
    """Build one wire signature entry over its own canonical body.

    Dual-signed feeds use one entry per CA key because the canonical body
    includes ``key_id``; each entry therefore carries its own payload.
    """
    payload = canonical_revocation_body(
        issued_at=issued_at,
        expires_at=expires_at,
        key_id=key_id,
        entries=entries,
    )
    return {
        "key_id": normalise_fingerprint(key_id),
        "content_hash": content_hash(payload),
        "signed_payload": base64.b64encode(payload).decode("ascii"),
        "signature": base64.b64encode(signature).decode("ascii"),
        "signature_algorithm": "ecdsa-p256-sha256",
    }


def build_feed(
    *,
    issued_at: _dt.datetime,
    expires_at: _dt.datetime,
    key_id: str,
    entries: list[RevocationEntry],
    signature: bytes,
) -> dict[str, Any]:
    """Assemble the wire feed around an already signed payload."""
    issued_text = _format_timestamp(issued_at)
    expires_text = _format_timestamp(expires_at)
    feed_entries = [entry.to_feed_dict() for entry in entries]
    entry = signature_entry(
        issued_at=issued_text,
        expires_at=expires_text,
        key_id=key_id,
        entries=feed_entries,
        signature=signature,
    )
    payload = base64.b64decode(entry["signed_payload"])
    return {
        "version": FEED_VERSION,
        "issued_at": issued_text,
        "expires_at": expires_text,
        "key_id": entry["key_id"],
        "revoked": json.loads(payload)["revoked"],
        "content_hash": entry["content_hash"],
        "signed_payload": entry["signed_payload"],
        "signature": entry["signature"],
        "signature_algorithm": entry["signature_algorithm"],
    }
