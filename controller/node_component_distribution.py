# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Signed Rust node component distribution, separate from controller plugins.

The node's existing API token authenticates controller-to-node calls. This
module provisions an independent, read-only ``component_update_token`` for
selected nodes to pull assigned releases. The token is only displayed once,
stored as a SHA-256 digest, and never returned by status/catalog routes.
"""

from __future__ import annotations

import hashlib
import hmac
import json
import os
import re
import secrets
import tempfile
import threading
import time
from pathlib import Path
from typing import Any, Callable

from fastapi import APIRouter, HTTPException, Request
from fastapi.responses import FileResponse
from pydantic import BaseModel, ConfigDict, Field

_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")
_RELEASE_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$")
_KEY_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$")
_MAX_ARTIFACT_BYTES = 128 * 1024 * 1024
_MAX_RELEASES_PER_NODE = 512
_STORE_VERSION = 1
_MAX_STATUS_BYTES = 512 * 1024
_MAX_STATUS_COMPONENTS = 512
_CATALOG_DOMAIN_V2 = b"ozma-component-catalog-v2"
_SCHEMA_VERSION = 2
_LEGACY_SCHEMA_VERSION = 1
_SIGNATURE_HEX_LENGTHS = {"ed25519": 128, "ml-dsa-65-v1": 6618}

try:  # controller package import
    from asset_trust import domain_separated_v2_message as _v2_message
except ImportError:  # pragma: no cover - direct module import
    from .asset_trust import domain_separated_v2_message as _v2_message


def _default_root() -> Path:
    configured = os.environ.get("OZMA_NODE_COMPONENT_STORE", "").strip()
    if configured:
        return Path(configured).expanduser()
    return Path(__file__).resolve().parent / "data" / "node_component_releases"


def _atomic_json(path: Path, payload: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temporary = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, ensure_ascii=False, separators=(",", ":"))
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(temporary, 0o600)
        os.replace(temporary, path)
    finally:
        try:
            os.unlink(temporary)
        except FileNotFoundError:
            pass


def _signed_bytes_v2(
    domain: bytes, algorithm: str, key_id: str, payload: dict[str, Any]
) -> bytes:
    encoded = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    return _v2_message(domain, algorithm, key_id, encoded)


class AssignmentRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    release_id: str = Field(min_length=1, max_length=128)
    enabled: bool = True


class ComponentStatus(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    id: str = Field(min_length=1, max_length=128, pattern=r"^[A-Za-z0-9][A-Za-z0-9._-]*$")
    version: str = Field(min_length=1, max_length=128, pattern=r"^[0-9A-Za-z.+-]+$")
    state: str = Field(pattern=r"^(staged|active|failed|rolled_back|revoked|revoked_pending_restart)$")
    release_id: str | None = Field(default=None, max_length=128, pattern=r"^[A-Za-z0-9][A-Za-z0-9_.-]*$")
    attempt_release_id: str | None = Field(default=None, max_length=128, pattern=r"^[A-Za-z0-9][A-Za-z0-9_.-]*$")
    attempt_version: str | None = Field(default=None, max_length=128, pattern=r"^[0-9A-Za-z.+-]+$")
    attempt_sha256: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")
    attempt_result: str | None = Field(default=None, pattern=r"^(failed|rolled_back)$")


class NodeUpdateStatus(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    catalog_generation: int = Field(ge=0, le=2**64 - 1)
    last_check_at: int = Field(ge=0, le=2**63 - 1)
    result: str = Field(pattern=r"^(success|failed)$")
    failure_category: str | None = Field(
        default=None,
        pattern=r"^(network|http|catalog|incompatible|download|storage|activation|revoked|unknown)$",
    )
    components: list[ComponentStatus] = Field(max_length=_MAX_STATUS_COMPONENTS)


class NodeComponentReleaseStore:
    """Immutable signed releases and mutable assignment/token/revocation state."""

    def __init__(self, root: str | os.PathLike[str] | None = None) -> None:
        self.root = Path(root).expanduser() if root else _default_root()
        self._lock = threading.RLock()
        self._index_path = self.root / "index.json"
        self._index: dict[str, Any] = {
            "version": _STORE_VERSION,
            "generation": 0,
            "releases": {},
            "assignments": {},
            "credentials": {},
            "statuses": {},
        }
        self._load()

    def _load(self) -> None:
        try:
            raw = json.loads(self._index_path.read_text(encoding="utf-8"))
        except FileNotFoundError:
            return
        except (OSError, json.JSONDecodeError) as exc:
            raise RuntimeError(f"cannot read node component store index: {self._index_path}") from exc
        if not isinstance(raw, dict) or raw.get("version") != _STORE_VERSION:
            raise RuntimeError("unsupported node component store index version")
        for field in ("releases", "assignments", "credentials"):
            if not isinstance(raw.get(field), dict):
                raise RuntimeError(f"invalid node component store index field: {field}")
        raw.setdefault("generation", 0)
        raw.setdefault("statuses", {})
        if not isinstance(raw["statuses"], dict):
            raise RuntimeError("invalid node component store index field: statuses")
        self._index = raw

    def _save(self, *, bump_catalog_generation: bool = True) -> None:
        if bump_catalog_generation:
            self._index["generation"] += 1
        _atomic_json(self._index_path, self._index)

    @staticmethod
    def _release_id(value: str) -> str:
        if not _RELEASE_ID.fullmatch(value):
            raise ValueError("invalid release_id")
        return value

    @staticmethod
    def _validate_node_id(node_id: str) -> str:
        if not node_id or len(node_id) > 255 or any(ord(char) < 32 or ord(char) == 127 for char in node_id):
            raise ValueError("invalid node id")
        return node_id

    def list_releases(self) -> list[dict[str, Any]]:
        with self._lock:
            return [dict(row["signed_release"]) for row in self._index["releases"].values()]

    def publish(self, signed_release: dict[str, Any], package: bytes) -> dict[str, Any]:
        try:
            payload = signed_release["payload"]
            if not isinstance(payload, dict):
                raise ValueError("release payload must be an object")
            if not isinstance(payload.get("release_id"), str):
                raise ValueError("release_id must be a string")
            release_id = self._release_id(payload["release_id"])
            manifest = payload["manifest"]
            if not isinstance(manifest, dict) or not isinstance(manifest.get("id"), str):
                raise ValueError("manifest id must be a string")
            component_id = manifest["id"]
            if not _ID.fullmatch(component_id):
                raise ValueError("invalid manifest component id")
            schema_version = payload.get("schema_version")
            if isinstance(schema_version, bool) or schema_version not in (
                _LEGACY_SCHEMA_VERSION,
                _SCHEMA_VERSION,
            ):
                raise ValueError("unsupported signed release schema_version")
            signature_algorithm = payload.get("signature_algorithm")
            if schema_version == _LEGACY_SCHEMA_VERSION:
                if signature_algorithm is not None:
                    raise ValueError("legacy v1 release cannot declare an algorithm")
                signature_algorithm = "ed25519"
            else:
                if signature_algorithm not in _SIGNATURE_HEX_LENGTHS:
                    raise ValueError("v2 release requires a supported signature_algorithm")
            if isinstance(payload.get("artifact_size"), bool) or payload.get("artifact_size") != len(package):
                raise ValueError("artifact_size does not match uploaded artifact")
            digest = hashlib.sha256(package).hexdigest()
            if not hmac.compare_digest(str(payload.get("artifact_sha256", "")).lower(), digest):
                raise ValueError("artifact_sha256 does not match uploaded artifact")
            if len(package) > _MAX_ARTIFACT_BYTES:
                raise ValueError("artifact exceeds the 128 MiB alpha limit")
            key_id = signed_release.get("key_id", "")
            if not isinstance(key_id, str):
                raise ValueError("signing key id must be a string")
            if not _KEY_ID.fullmatch(key_id):
                raise ValueError("invalid signing key id")
            signature_hex = signed_release.get("signature_hex", "")
            if not isinstance(signature_hex, str):
                raise ValueError("signature_hex must be a string")
            if (
                len(signature_hex) != _SIGNATURE_HEX_LENGTHS[signature_algorithm]
                or signature_hex.lower() != signature_hex
            ):
                raise ValueError(
                    f"signature_hex must contain a {signature_algorithm} signature"
                )
            bytes.fromhex(signature_hex)
            if isinstance(payload.get("created_at"), bool) or not isinstance(payload.get("created_at"), int):
                raise ValueError("created_at must be a Unix timestamp")
            artifact_sha256 = str(payload.get("artifact_sha256", ""))
            if not re.fullmatch(r"[0-9a-f]{64}", artifact_sha256):
                raise ValueError("artifact_sha256 must be 64 lowercase hex characters")
            # Validate required signature payload fields while preserving their
            # supplied order; the release itself remains opaque and immutable.
            required = ("core_abi", "version", "sha256", "entrypoint")
            if any(field not in manifest for field in required):
                raise ValueError("manifest is missing a required component field")
            if not isinstance(payload.get("target_triple"), str) or not payload["target_triple"]:
                raise ValueError("target_triple is required")
            # Rebuild the typed record's declared field order. A publisher's
            # JSON whitespace/key order is not part of the Ed25519 contract.
            manifest_order = (
                "id", "version", "core_abi", "core_version_req", "origin",
                "capabilities", "requires", "sha256", "entrypoint",
            )
            if any(field not in manifest for field in manifest_order):
                raise ValueError("manifest is missing a required ComponentManifest field")
            if any(not isinstance(manifest[field], str) for field in (
                "id", "version", "core_version_req", "entrypoint"
            )):
                raise ValueError("manifest string fields have invalid types")
            if isinstance(manifest["core_abi"], bool) or not isinstance(manifest["core_abi"], int):
                raise ValueError("manifest core_abi must be an integer")
            if not isinstance(manifest["capabilities"], list) or any(
                not isinstance(capability, str) for capability in manifest["capabilities"]
            ):
                raise ValueError("manifest capabilities must be strings")
            if not isinstance(manifest["requires"], list) or any(
                not isinstance(dependency, dict)
                or not isinstance(dependency.get("id"), str)
                or not isinstance(dependency.get("version_req"), str)
                for dependency in manifest["requires"]
            ):
                raise ValueError("manifest dependencies have invalid types")
            if manifest["sha256"] is not None and not isinstance(manifest["sha256"], str):
                raise ValueError("manifest sha256 must be a string or null")
            normalized_manifest = {field: manifest[field] for field in manifest_order if field in manifest}
            origin = normalized_manifest.get("origin")
            if isinstance(origin, dict) and "ThirdParty" in origin and isinstance(origin["ThirdParty"], dict):
                details = origin["ThirdParty"]
                normalized_manifest["origin"] = {
                    "ThirdParty": {
                        "publisher": details["publisher"],
                        "verified": details["verified"],
                    }
                }
            elif origin == "InTree" or (isinstance(origin, dict) and "InTree" in origin):
                normalized_manifest["origin"] = "InTree"
            if isinstance(normalized_manifest.get("requires"), list):
                normalized_manifest["requires"] = [
                    {field: dependency[field] for field in ("id", "version_req") if field in dependency}
                    if isinstance(dependency, dict) else dependency
                    for dependency in normalized_manifest["requires"]
                ]
            normalized_payload = {
                "schema_version": payload["schema_version"],
                "release_id": release_id,
                "manifest": normalized_manifest,
                "target_triple": payload["target_triple"],
                "artifact_size": payload["artifact_size"],
                "artifact_sha256": artifact_sha256,
                "created_at": payload["created_at"],
            }
            if schema_version == _SCHEMA_VERSION:
                normalized_payload["signature_algorithm"] = signature_algorithm
            signed_release = {
                "payload": normalized_payload,
                "key_id": signed_release["key_id"],
                "signature_hex": signature_hex,
            }
        except (KeyError, TypeError, ValueError) as exc:
            raise ValueError(f"invalid signed release: {exc}") from exc

        with self._lock:
            if release_id in self._index["releases"]:
                raise FileExistsError("release_id already exists; signed releases are immutable")
            directory = self.root / "artifacts" / release_id
            directory.mkdir(parents=True, exist_ok=True)
            artifact_path = directory / "package.ozc"
            fd, temporary = tempfile.mkstemp(prefix=".package.", dir=directory)
            try:
                with os.fdopen(fd, "wb") as handle:
                    handle.write(package)
                    handle.flush()
                    os.fsync(handle.fileno())
                os.chmod(temporary, 0o600)
                os.replace(temporary, artifact_path)
            finally:
                try:
                    os.unlink(temporary)
                except FileNotFoundError:
                    pass
            row = {
                "signed_release": signed_release,
                "published_at": time.time(),
                "revoked": False,
                "artifact_sha256": digest,
            }
            self._index["releases"][release_id] = row
            self._save()
        return {"release_id": release_id, "published_at": row["published_at"]}

    def assign(self, node_id: str, release_id: str, enabled: bool) -> dict[str, Any]:
        self._validate_node_id(node_id)
        release_id = self._release_id(release_id)
        with self._lock:
            release = self._index["releases"].get(release_id)
            if release is None:
                raise KeyError("release not found")
            if release["revoked"] and enabled:
                raise ValueError("cannot enable a revoked release")
            rows = self._index["assignments"].setdefault(node_id, {})
            if release_id not in rows and len(rows) >= _MAX_RELEASES_PER_NODE:
                raise ValueError("node already has the maximum number of assigned releases")
            row = {"release_id": release_id, "enabled": enabled, "updated_at": time.time()}
            rows[release_id] = row
            self._save()
            return dict(row)

    def assignments(self, node_id: str) -> list[dict[str, Any]]:
        self._validate_node_id(node_id)
        with self._lock:
            return [dict(row) for row in self._index["assignments"].get(node_id, {}).values()]

    def revoke(self, release_id: str) -> dict[str, Any]:
        release_id = self._release_id(release_id)
        with self._lock:
            release = self._index["releases"].get(release_id)
            if release is None:
                raise KeyError("release not found")
            if not release["revoked"]:
                release["revoked"] = True
                release["revoked_at"] = time.time()
                for rows in self._index["assignments"].values():
                    if release_id in rows:
                        rows[release_id]["enabled"] = False
                self._save()
            return {"release_id": release_id, "revoked": True}

    def provision_token(self, node_id: str) -> str:
        self._validate_node_id(node_id)
        token = "ozmacu_" + secrets.token_urlsafe(32)
        with self._lock:
            self._index["credentials"][node_id] = {
                "token_sha256": hashlib.sha256(token.encode("utf-8")).hexdigest(),
                "created_at": time.time(),
            }
            self._save(bump_catalog_generation=False)
        return token

    def revoke_token(self, node_id: str) -> bool:
        self._validate_node_id(node_id)
        with self._lock:
            removed = self._index["credentials"].pop(node_id, None) is not None
            if removed:
                self._save(bump_catalog_generation=False)
            return removed

    def authenticate_node(self, node_id: str, token: str) -> bool:
        try:
            self._validate_node_id(node_id)
        except ValueError:
            return False
        with self._lock:
            expected = self._index["credentials"].get(node_id, {}).get("token_sha256", "")
        actual = hashlib.sha256(token.encode("utf-8")).hexdigest() if token else ""
        return bool(expected) and hmac.compare_digest(expected, actual)

    def node_catalog(self, node_id: str) -> tuple[list[dict[str, Any]], list[str], int]:
        self._validate_node_id(node_id)
        with self._lock:
            assigned = self._index["assignments"].get(node_id, {})
            releases = []
            revoked_ids = []
            for release_id, assignment in assigned.items():
                release = self._index["releases"].get(release_id)
                if release is None:
                    continue
                if release["revoked"]:
                    revoked_ids.append(release_id)
                elif assignment.get("enabled"):
                    releases.append(release["signed_release"])
            return releases, sorted(revoked_ids), int(self._index["generation"])

    def artifact_path(self, release_id: str) -> Path:
        release_id = self._release_id(release_id)
        with self._lock:
            if release_id not in self._index["releases"]:
                raise KeyError("release not found")
            return self.root / "artifacts" / release_id / "package.ozc"

    def release_for_node(self, node_id: str, release_id: str) -> bool:
        with self._lock:
            assignment = self._index["assignments"].get(node_id, {}).get(release_id)
            release = self._index["releases"].get(release_id)
            return bool(assignment and assignment.get("enabled") and release and not release["revoked"])

    def update_status(self, node_id: str, status: NodeUpdateStatus) -> dict[str, Any]:
        self._validate_node_id(node_id)
        component_ids = [component.id for component in status.components]
        if len(component_ids) != len(set(component_ids)):
            raise ValueError("component status contains duplicate ids")
        if status.result == "success" and status.failure_category is not None:
            raise ValueError("successful status cannot have a failure category")
        if status.result == "failed" and status.failure_category is None:
            raise ValueError("failed status requires a failure category")
        if status.last_check_at > int(time.time()) + 300:
            raise ValueError("last_check_at is too far in the future")
        value = status.model_dump(mode="json")
        with self._lock:
            previous = self._index["statuses"].get(node_id)
            if previous and status.last_check_at < previous.get("last_check_at", 0):
                raise ValueError("stale component update status")
            self._index["statuses"][node_id] = value
            self._save(bump_catalog_generation=False)
        return value

    def node_status(self, node_id: str) -> dict[str, Any] | None:
        self._validate_node_id(node_id)
        with self._lock:
            value = self._index["statuses"].get(node_id)
            return dict(value) if value is not None else None

    def all_statuses(self) -> dict[str, dict[str, Any]]:
        with self._lock:
            return {node_id: dict(value) for node_id, value in self._index["statuses"].items()}


def build_router(
    store: NodeComponentReleaseStore,
    require_scope: Callable[[Request, str], Any],
    admin_scope: str,
    catalog_signing_key: Any | None,
    catalog_key_id: str = "controller",
    catalog_algorithm: str = "ed25519",
) -> APIRouter:
    """Build admin publishing and separately credentialed node pull routes."""
    router = APIRouter(prefix="/api/v1/node-components", tags=["node-components"])

    def node_token(request: Request, node_id: str) -> None:
        authorization = request.headers.get("authorization", "")
        token = authorization[7:].strip() if authorization.startswith("Bearer ") else ""
        if not store.authenticate_node(node_id, token):
            raise HTTPException(401, "Valid component update credential required")

    @router.post("/releases", status_code=201)
    async def publish_release(request: Request) -> dict[str, Any]:
        require_scope(request, admin_scope)
        content_length = request.headers.get("content-length")
        if content_length is None:
            raise HTTPException(411, "Content-Length is required for bounded component uploads")
        try:
            declared_length = int(content_length)
            if declared_length < 1:
                raise HTTPException(400, "Content-Length must be positive")
            if declared_length > _MAX_ARTIFACT_BYTES + 2 * 1024 * 1024:
                raise HTTPException(413, "component upload exceeds the 128 MiB alpha limit")
        except ValueError as exc:
            raise HTTPException(400, "invalid Content-Length") from exc
        form = await request.form()
        raw_release = form.get("signed_release")
        upload = form.get("artifact")
        if not isinstance(raw_release, str) or not hasattr(upload, "read"):
            raise HTTPException(400, "multipart fields 'signed_release' and 'artifact' are required")
        try:
            signed_release = json.loads(raw_release)
            if not isinstance(signed_release, dict):
                raise ValueError("signed_release must be a JSON object")
            package = await upload.read(_MAX_ARTIFACT_BYTES + 1)
            if len(package) > _MAX_ARTIFACT_BYTES:
                raise ValueError("artifact exceeds the 128 MiB alpha limit")
            result = store.publish(signed_release, package)
        except json.JSONDecodeError as exc:
            raise HTTPException(422, "signed_release must be valid JSON") from exc
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        except FileExistsError as exc:
            raise HTTPException(409, str(exc)) from exc
        return {"ok": True, "release": result}

    @router.get("/releases")
    async def list_releases(request: Request) -> dict[str, Any]:
        require_scope(request, admin_scope)
        return {"releases": store.list_releases()}

    @router.get("/statuses")
    async def list_node_statuses(request: Request) -> dict[str, Any]:
        require_scope(request, admin_scope)
        return {"statuses": store.all_statuses()}

    @router.get("/statuses/{node_id}")
    async def get_node_status(node_id: str, request: Request) -> dict[str, Any]:
        require_scope(request, admin_scope)
        status = store.node_status(node_id)
        if status is None:
            raise HTTPException(404, "component update status not found")
        return {"node_id": node_id, "status": status}

    @router.post("/assignments/{node_id}")
    async def assign_release(node_id: str, payload: AssignmentRequest, request: Request) -> dict[str, Any]:
        require_scope(request, admin_scope)
        try:
            assignment = store.assign(node_id, payload.release_id, payload.enabled)
        except KeyError as exc:
            raise HTTPException(404, str(exc)) from exc
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        return {"ok": True, "assignment": assignment}

    @router.get("/assignments/{node_id}")
    async def list_assignments(node_id: str, request: Request) -> dict[str, Any]:
        require_scope(request, admin_scope)
        return {"node_id": node_id, "assignments": store.assignments(node_id)}

    @router.delete("/releases/{release_id}")
    async def revoke_release(release_id: str, request: Request) -> dict[str, Any]:
        require_scope(request, admin_scope)
        try:
            result = store.revoke(release_id)
        except KeyError as exc:
            raise HTTPException(404, str(exc)) from exc
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        return {"ok": True, **result}

    @router.post("/credentials/{node_id}")
    async def provision_node_credential(node_id: str, request: Request) -> dict[str, Any]:
        require_scope(request, admin_scope)
        try:
            token = store.provision_token(node_id)
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        return {"node_id": node_id, "component_update_token": token, "returned_once": True}

    @router.delete("/credentials/{node_id}")
    async def revoke_node_credential(node_id: str, request: Request) -> dict[str, Any]:
        require_scope(request, admin_scope)
        try:
            removed = store.revoke_token(node_id)
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        return {"node_id": node_id, "revoked": removed}

    @router.get("/nodes/{node_id}/catalog")
    async def node_catalog(node_id: str, request: Request) -> dict[str, Any]:
        node_token(request, node_id)
        if catalog_signing_key is None:
            raise HTTPException(503, "Component catalog signing key is not configured")
        if not _KEY_ID.fullmatch(catalog_key_id):
            raise HTTPException(503, "Component catalog signing key id is invalid")
        if catalog_algorithm not in _SIGNATURE_HEX_LENGTHS:
            raise HTTPException(503, "Component catalog signature algorithm is invalid")
        releases, revoked_ids, generation = store.node_catalog(node_id)
        now = int(time.time())
        payload = {
            "schema_version": _SCHEMA_VERSION,
            "generation": generation,
            "generated_at": now,
            "expires_at": now + 300,
            "releases": releases,
            "revoked_release_ids": revoked_ids,
            "signature_algorithm": catalog_algorithm,
        }
        signature = catalog_signing_key.sign(
            _signed_bytes_v2(_CATALOG_DOMAIN_V2, catalog_algorithm, catalog_key_id, payload)
        )
        if isinstance(signature, str):
            signature = bytes.fromhex(signature)
        return {"payload": payload, "key_id": catalog_key_id, "signature_hex": signature.hex()}

    @router.post("/nodes/{node_id}/status")
    async def node_update_status(node_id: str, request: Request) -> dict[str, Any]:
        node_token(request, node_id)
        content_length = request.headers.get("content-length")
        if content_length is None:
            raise HTTPException(411, "Content-Length is required for update status")
        try:
            declared_length = int(content_length)
        except ValueError as exc:
            raise HTTPException(400, "invalid Content-Length") from exc
        if declared_length < 1 or declared_length > _MAX_STATUS_BYTES:
            raise HTTPException(413, "component update status exceeds the size limit")
        try:
            status = NodeUpdateStatus.model_validate(await request.json())
            saved = store.update_status(node_id, status)
        except (ValueError, TypeError) as exc:
            raise HTTPException(422, "invalid component update status") from exc
        return {"ok": True, "node_id": node_id, "status": saved}

    @router.get("/nodes/{node_id}/artifacts/{release_id}")
    async def download_artifact(node_id: str, release_id: str, request: Request):
        node_token(request, node_id)
        if not store.release_for_node(node_id, release_id):
            raise HTTPException(404, "Assigned component release not found")
        try:
            path = store.artifact_path(release_id)
        except KeyError as exc:
            raise HTTPException(404, "Component artifact not found") from exc
        return FileResponse(path, media_type="application/vnd.ozma.component", filename=f"{release_id}.ozc")

    return router
