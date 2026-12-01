# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Kernel-style dynamic Component Manager for the Ozma Controller.

Models the Controller core as a stable microkernel with a versioned ABI
(`CORE_ABI_VERSION`, `CORE_VERSION`) and dynamically loadable, hot-updatable,
reference-counted components (`insmod` / `rmmod` / `lsmod` / `modinfo`).
"""

from __future__ import annotations

import hashlib
import importlib.util
import json
import logging
import re
import sys
import threading
import uuid
from dataclasses import dataclass, field
from datetime import datetime, timezone
from enum import StrEnum
from pathlib import Path
from types import ModuleType
from typing import Any, Callable

from fastapi import APIRouter, Body, FastAPI, HTTPException, Request, Response
from pydantic import BaseModel

logger = logging.getLogger(__name__)

CORE_ABI_VERSION: int = 1
CORE_VERSION: str = "0.1.0"

_COMPONENT_ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
_SEMVER_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)(?:[-+][0-9A-Za-z.-]+)?$")


class ComponentOrigin(StrEnum):
    """Trust origin classification for a loadable component."""

    IN_TREE = "in-tree"
    THIRD_PARTY = "third-party"


class ComponentError(Exception):
    """Base error for component lifecycle, validation, and policy failures."""

    status_code: int = 400
    code: str = "component_error"

    def __init__(self, message: str, *, code: str | None = None, status_code: int | None = None) -> None:
        super().__init__(message)
        if code is not None:
            self.code = code
        if status_code is not None:
            self.status_code = status_code


class ComponentNotFoundError(ComponentError):
    status_code = 404
    code = "component_not_found"


class ComponentAlreadyLoadedError(ComponentError):
    status_code = 409
    code = "component_already_loaded"


class ComponentInUseError(ComponentError):
    status_code = 409
    code = "component_in_use"


class ComponentABIError(ComponentError):
    status_code = 422
    code = "component_abi_incompatible"


class ComponentDependencyError(ComponentError):
    status_code = 422
    code = "component_dependency_error"


class ComponentPolicyError(ComponentError):
    status_code = 403
    code = "component_policy_violation"


class ComponentIntegrityError(ComponentError):
    status_code = 403
    code = "component_integrity_error"


class ComponentLifecycleError(ComponentError):
    status_code = 422
    code = "component_lifecycle_error"


def _parse_semver(version: str) -> tuple[int, int, int]:
    match = _SEMVER_RE.match(version.strip())
    if not match:
        raise ComponentError(f"Invalid semantic version: {version!r}", code="invalid_manifest")
    return int(match.group(1)), int(match.group(2)), int(match.group(3))


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


@dataclass(frozen=True)
class ComponentRequirement:
    """Dependency requirement declared in a component manifest."""

    id: str
    min_version: str | None = None

    def to_dict(self) -> dict[str, Any]:
        return {"id": self.id, "min_version": self.min_version}


@dataclass(frozen=True)
class ComponentManifest:
    """Validated metadata from a component's ``manifest.json``."""

    id: str
    version: str
    core_abi: int
    origin: ComponentOrigin
    entrypoint: str
    core_version_min: str | None = None
    core_version_max: str | None = None
    publisher: str = ""
    capabilities: tuple[str, ...] = ()
    requires: tuple[ComponentRequirement, ...] = ()
    sha256: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> ComponentManifest:
        if not isinstance(data, dict):
            raise ComponentError("Manifest must be a JSON object", code="invalid_manifest")

        comp_id = str(data.get("id") or "").strip()
        if not _COMPONENT_ID_RE.match(comp_id):
            raise ComponentError(
                f"Invalid component id {comp_id!r}; must match {_COMPONENT_ID_RE.pattern}",
                code="invalid_manifest",
            )

        version = str(data.get("version") or "").strip()
        _parse_semver(version)

        raw_abi = data.get("core_abi")
        if isinstance(raw_abi, bool) or not isinstance(raw_abi, int):
            raise ComponentError("Manifest 'core_abi' must be an integer", code="invalid_manifest")

        raw_origin = str(data.get("origin") or "").strip()
        try:
            origin = ComponentOrigin(raw_origin)
        except ValueError as exc:
            raise ComponentError(
                f"Invalid component origin {raw_origin!r}; expected 'in-tree' or 'third-party'",
                code="invalid_manifest",
            ) from exc

        entrypoint = str(data.get("entrypoint") or "").strip()
        if not entrypoint:
            raise ComponentError("Manifest 'entrypoint' is required", code="invalid_manifest")

        core_version_min = data.get("core_version_min")
        if core_version_min is not None:
            core_version_min = str(core_version_min).strip()
            _parse_semver(core_version_min)

        core_version_max = data.get("core_version_max")
        if core_version_max is not None:
            core_version_max = str(core_version_max).strip()
            _parse_semver(core_version_max)

        raw_caps = data.get("capabilities") or []
        if not isinstance(raw_caps, list) or not all(isinstance(c, str) and c.strip() for c in raw_caps):
            raise ComponentError("Manifest 'capabilities' must be a list of strings", code="invalid_manifest")

        raw_reqs = data.get("requires") or []
        if not isinstance(raw_reqs, list):
            raise ComponentError("Manifest 'requires' must be a list", code="invalid_manifest")

        requires: list[ComponentRequirement] = []
        for item in raw_reqs:
            if not isinstance(item, dict) or not str(item.get("id") or "").strip():
                raise ComponentError("Each 'requires' entry must be an object with 'id'", code="invalid_manifest")
            req_id = str(item["id"]).strip()
            if not _COMPONENT_ID_RE.match(req_id):
                raise ComponentError(f"Invalid dependency id {req_id!r}", code="invalid_manifest")
            req_min = item.get("min_version")
            if req_min is not None:
                req_min = str(req_min).strip()
                _parse_semver(req_min)
            requires.append(ComponentRequirement(id=req_id, min_version=req_min))

        sha256 = data.get("sha256")
        if sha256 is not None:
            sha256 = str(sha256).strip().lower()
            if not re.fullmatch(r"[0-9a-f]{64}", sha256):
                raise ComponentError("Manifest 'sha256' must be a 64-character hex digest", code="invalid_manifest")

        return cls(
            id=comp_id,
            version=version,
            core_abi=raw_abi,
            origin=origin,
            entrypoint=entrypoint,
            core_version_min=core_version_min,
            core_version_max=core_version_max,
            publisher=str(data.get("publisher") or "").strip(),
            capabilities=tuple(c.strip() for c in raw_caps),
            requires=tuple(requires),
            sha256=sha256,
        )

    def to_dict(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "version": self.version,
            "core_abi": self.core_abi,
            "core_version_min": self.core_version_min,
            "core_version_max": self.core_version_max,
            "origin": self.origin.value,
            "publisher": self.publisher,
            "capabilities": list(self.capabilities),
            "requires": [r.to_dict() for r in self.requires],
            "entrypoint": self.entrypoint,
            "sha256": self.sha256,
        }


@dataclass(frozen=True)
class ComponentPolicy:
    """Security and admission policy for dynamically loaded components."""

    allow_third_party: bool = True
    require_sha256_for_third_party: bool = True
    allowed_third_party_capabilities: frozenset[str] | None = None


@dataclass
class ComponentContext:
    """Execution context passed to a component's lifecycle hooks."""

    component_id: str
    version: str
    manifest: ComponentManifest
    component_dir: Path
    router: APIRouter
    core_boot_id: str
    core_abi: int
    core_version: str
    capabilities: dict[str, Any] = field(default_factory=dict)
    state: dict[str, Any] = field(default_factory=dict)

    def register_capability(self, name: str, handler: Any) -> None:
        """Register a named capability handler exposed by this component."""
        self.capabilities[name] = handler


@dataclass
class _LoadedComponent:
    manifest: ComponentManifest
    component_dir: Path
    entrypoint_path: Path
    computed_sha256: str
    module_name: str
    module: ModuleType
    ctx: ComponentContext
    sub_app: FastAPI
    generation: int
    loaded_at: str
    updated_at: str
    refcount: int = 0

    def to_info(self, *, dependents: list[str] | None = None) -> dict[str, Any]:
        return {
            "id": self.manifest.id,
            "version": self.manifest.version,
            "core_abi": self.manifest.core_abi,
            "origin": self.manifest.origin.value,
            "publisher": self.manifest.publisher,
            "capabilities": list(self.manifest.capabilities),
            "registered_capabilities": sorted(self.ctx.capabilities.keys()),
            "requires": [r.to_dict() for r in self.manifest.requires],
            "entrypoint": self.manifest.entrypoint,
            "sha256": self.computed_sha256,
            "component_dir": str(self.component_dir),
            "generation": self.generation,
            "refcount": self.refcount,
            "dependents": dependents if dependents is not None else [],
            "loaded_at": self.loaded_at,
            "updated_at": self.updated_at,
        }


class ComponentManager:
    """Kernel-style dynamic component registry, loader, and HTTP dispatcher."""

    def __init__(
        self,
        *,
        policy: ComponentPolicy | None = None,
        core_abi_version: int = CORE_ABI_VERSION,
        core_version: str = CORE_VERSION,
    ) -> None:
        self.core_boot_id: str = str(uuid.uuid4())
        self.core_abi_version: int = core_abi_version
        self.core_version: str = core_version
        self.policy: ComponentPolicy = policy or ComponentPolicy()
        self._lock = threading.RLock()
        self._components: dict[str, _LoadedComponent] = {}

    def _read_manifest(self, component_dir: str | Path) -> tuple[Path, ComponentManifest]:
        base_dir = Path(component_dir).resolve()
        if not base_dir.is_dir():
            raise ComponentError(f"Component directory does not exist: {base_dir}", code="invalid_component_dir")
        manifest_path = base_dir / "manifest.json"
        if not manifest_path.is_file():
            raise ComponentError(f"Missing manifest.json in {base_dir}", code="invalid_manifest")
        try:
            raw = json.loads(manifest_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            raise ComponentError(f"Failed to parse manifest.json: {exc}", code="invalid_manifest") from exc
        return base_dir, ComponentManifest.from_dict(raw)

    def _validate_compatibility(self, manifest: ComponentManifest) -> None:
        if manifest.core_abi != self.core_abi_version:
            raise ComponentABIError(
                f"Component {manifest.id!r} requires core_abi={manifest.core_abi}, "
                f"but core provides ABI {self.core_abi_version}"
            )
        core_ver = _parse_semver(self.core_version)
        if manifest.core_version_min is not None and core_ver < _parse_semver(manifest.core_version_min):
            raise ComponentABIError(
                f"Component {manifest.id!r} requires core_version >= {manifest.core_version_min}, "
                f"got {self.core_version}"
            )
        if manifest.core_version_max is not None and core_ver > _parse_semver(manifest.core_version_max):
            raise ComponentABIError(
                f"Component {manifest.id!r} requires core_version <= {manifest.core_version_max}, "
                f"got {self.core_version}"
            )

    def _validate_policy_and_entrypoint(
        self, base_dir: Path, manifest: ComponentManifest
    ) -> tuple[Path, str]:
        if manifest.origin == ComponentOrigin.THIRD_PARTY:
            if not self.policy.allow_third_party:
                raise ComponentPolicyError(
                    f"Third-party component {manifest.id!r} is disallowed by policy"
                )
            if self.policy.allowed_third_party_capabilities is not None:
                disallowed = [
                    cap for cap in manifest.capabilities
                    if cap not in self.policy.allowed_third_party_capabilities
                ]
                if disallowed:
                    raise ComponentPolicyError(
                        f"Third-party component {manifest.id!r} requests disallowed "
                        f"capabilities: {', '.join(disallowed)}"
                    )

        entrypoint_path = (base_dir / manifest.entrypoint).resolve()
        if not entrypoint_path.is_relative_to(base_dir):
            raise ComponentPolicyError(
                f"Component {manifest.id!r} entrypoint escapes component directory"
            )
        if not entrypoint_path.is_file():
            raise ComponentError(
                f"Component {manifest.id!r} entrypoint not found: {manifest.entrypoint}",
                code="missing_entrypoint",
            )

        actual_sha256 = _sha256_file(entrypoint_path)
        if manifest.origin == ComponentOrigin.THIRD_PARTY and self.policy.require_sha256_for_third_party:
            if not manifest.sha256:
                raise ComponentIntegrityError(
                    f"Third-party component {manifest.id!r} requires a manifest sha256"
                )
        if manifest.sha256 and actual_sha256 != manifest.sha256:
            raise ComponentIntegrityError(
                f"SHA-256 mismatch for component {manifest.id!r}: "
                f"expected {manifest.sha256}, got {actual_sha256}"
            )

        return entrypoint_path, actual_sha256

    def _validate_dependencies(self, manifest: ComponentManifest) -> None:
        for req in manifest.requires:
            if req.id == manifest.id:
                raise ComponentDependencyError(f"Component {manifest.id!r} cannot depend on itself")
            dep = self._components.get(req.id)
            if dep is None:
                raise ComponentDependencyError(
                    f"Component {manifest.id!r} requires missing dependency {req.id!r}"
                )
            if req.min_version is not None:
                if _parse_semver(dep.manifest.version) < _parse_semver(req.min_version):
                    raise ComponentDependencyError(
                        f"Component {manifest.id!r} requires {req.id!r} >= {req.min_version}, "
                        f"but {dep.manifest.version} is loaded"
                    )

    def _validate_dependents_after_update(self, manifest: ComponentManifest) -> None:
        new_ver = _parse_semver(manifest.version)
        for other in self._components.values():
            if other.manifest.id == manifest.id:
                continue
            for req in other.manifest.requires:
                if req.id == manifest.id and req.min_version is not None:
                    if new_ver < _parse_semver(req.min_version):
                        raise ComponentDependencyError(
                            f"Cannot update {manifest.id!r} to {manifest.version}: "
                            f"loaded component {other.manifest.id!r} requires >= {req.min_version}"
                        )

    def _stage_component(
        self,
        base_dir: Path,
        manifest: ComponentManifest,
        entrypoint_path: Path,
        computed_sha256: str,
        *,
        generation: int,
        loaded_at: str | None = None,
        refcount: int = 0,
    ) -> _LoadedComponent:
        safe_id = re.sub(r"[^a-zA-Z0-9_]", "_", manifest.id)
        module_name = f"ozma_component_{safe_id}_g{generation}_{uuid.uuid4().hex[:8]}"
        spec = importlib.util.spec_from_file_location(module_name, str(entrypoint_path))
        if spec is None or spec.loader is None:
            raise ComponentLifecycleError(
                f"Could not create module spec for component {manifest.id!r}"
            )

        module = importlib.util.module_from_spec(spec)
        sys.modules[module_name] = module
        registered = False
        ctx = ComponentContext(
            component_id=manifest.id,
            version=manifest.version,
            manifest=manifest,
            component_dir=base_dir,
            router=APIRouter(),
            core_boot_id=self.core_boot_id,
            core_abi=self.core_abi_version,
            core_version=self.core_version,
        )

        try:
            spec.loader.exec_module(module)
            register_fn = getattr(module, "register", None)
            if not callable(register_fn):
                raise ComponentLifecycleError(
                    f"Component {manifest.id!r} entrypoint must define a callable register(ctx)"
                )
            register_fn(ctx)
            registered = True

            health_fn = getattr(module, "health_check", None)
            if callable(health_fn):
                healthy = health_fn(ctx)
                if healthy is False:
                    raise ComponentLifecycleError(
                        f"Component {manifest.id!r} health_check(ctx) returned False"
                    )

            sub_app = FastAPI(title=f"ozma-component-{manifest.id}", version=manifest.version)
            sub_app.include_router(ctx.router)
        except Exception as exc:
            if registered:
                self._call_unregister_best_effort(module, ctx)
            sys.modules.pop(module_name, None)
            if isinstance(exc, ComponentError):
                raise
            raise ComponentLifecycleError(
                f"Failed to stage component {manifest.id!r} v{manifest.version}: {exc}"
            ) from exc

        now = datetime.now(timezone.utc).isoformat()
        return _LoadedComponent(
            manifest=manifest,
            component_dir=base_dir,
            entrypoint_path=entrypoint_path,
            computed_sha256=computed_sha256,
            module_name=module_name,
            module=module,
            ctx=ctx,
            sub_app=sub_app,
            generation=generation,
            loaded_at=loaded_at or now,
            updated_at=now,
            refcount=refcount,
        )

    @staticmethod
    def _call_unregister_best_effort(module: ModuleType, ctx: ComponentContext) -> None:
        unregister_fn: Callable[[ComponentContext], Any] | None = getattr(module, "unregister", None)
        if callable(unregister_fn):
            try:
                unregister_fn(ctx)
            except Exception as exc:  # pragma: no cover - defensive cleanup
                logger.warning("unregister(%s) raised during cleanup: %s", ctx.component_id, exc)

    def _dependents_of(self, component_id: str) -> list[str]:
        return sorted(
            entry.manifest.id
            for entry in self._components.values()
            if any(req.id == component_id for req in entry.manifest.requires)
        )

    def load_component(self, component_dir: str | Path) -> dict[str, Any]:
        """Load and activate a component from ``component_dir`` (``insmod``)."""
        with self._lock:
            base_dir, manifest = self._read_manifest(component_dir)
            if manifest.id in self._components:
                raise ComponentAlreadyLoadedError(
                    f"Component {manifest.id!r} is already loaded; use update instead"
                )
            self._validate_compatibility(manifest)
            entrypoint_path, computed_sha256 = self._validate_policy_and_entrypoint(base_dir, manifest)
            self._validate_dependencies(manifest)

            entry = self._stage_component(
                base_dir,
                manifest,
                entrypoint_path,
                computed_sha256,
                generation=1,
            )

            for req in manifest.requires:
                self._components[req.id].refcount += 1
            self._components[manifest.id] = entry
            return entry.to_info(dependents=[])

    def update_component(
        self,
        component_dir: str | Path,
        *,
        expected_id: str | None = None,
    ) -> dict[str, Any]:
        """Hot-update an active component without restarting the core.

        Stages and validates the new version before atomically swapping the
        active entry and router. Rolls back cleanly to the previous version if
        validation, ``register(ctx)``, or ``health_check(ctx)`` fails.
        """
        with self._lock:
            base_dir, manifest = self._read_manifest(component_dir)
            if expected_id is not None and manifest.id != expected_id:
                raise ComponentError(
                    f"Manifest id {manifest.id!r} does not match target component {expected_id!r}",
                    code="component_id_mismatch",
                )
            old_entry = self._components.get(manifest.id)
            if old_entry is None:
                raise ComponentNotFoundError(f"Component {manifest.id!r} is not loaded")

            self._validate_compatibility(manifest)
            entrypoint_path, computed_sha256 = self._validate_policy_and_entrypoint(base_dir, manifest)
            self._validate_dependencies(manifest)
            self._validate_dependents_after_update(manifest)

            new_entry = self._stage_component(
                base_dir,
                manifest,
                entrypoint_path,
                computed_sha256,
                generation=old_entry.generation + 1,
                loaded_at=old_entry.loaded_at,
                refcount=old_entry.refcount,
            )

            # Atomic swap
            old_req_ids = {r.id for r in old_entry.manifest.requires}
            new_req_ids = {r.id for r in manifest.requires}
            for dep_id in new_req_ids - old_req_ids:
                self._components[dep_id].refcount += 1
            for dep_id in old_req_ids - new_req_ids:
                self._components[dep_id].refcount = max(0, self._components[dep_id].refcount - 1)

            self._components[manifest.id] = new_entry

            # Tear down old version after swap
            self._call_unregister_best_effort(old_entry.module, old_entry.ctx)
            sys.modules.pop(old_entry.module_name, None)

            return new_entry.to_info(dependents=self._dependents_of(manifest.id))

    def unload_component(self, component_id: str) -> None:
        """Unload a component if its reference count is zero (``rmmod``)."""
        with self._lock:
            entry = self._components.get(component_id)
            if entry is None:
                raise ComponentNotFoundError(f"Component {component_id!r} is not loaded")
            if entry.refcount > 0:
                dependents = self._dependents_of(component_id)
                raise ComponentInUseError(
                    f"Component {component_id!r} is in use (refcount={entry.refcount}, "
                    f"dependents={dependents})"
                )

            unregister_fn = getattr(entry.module, "unregister", None)
            if callable(unregister_fn):
                unregister_fn(entry.ctx)

            del self._components[component_id]
            sys.modules.pop(entry.module_name, None)

            for req in entry.manifest.requires:
                dep = self._components.get(req.id)
                if dep is not None:
                    dep.refcount = max(0, dep.refcount - 1)

    def list_components(self) -> list[dict[str, Any]]:
        """Return metadata for all currently loaded components (``lsmod``)."""
        with self._lock:
            return [
                entry.to_info(dependents=self._dependents_of(comp_id))
                for comp_id, entry in sorted(self._components.items())
            ]

    def get_component(self, component_id: str) -> dict[str, Any]:
        """Return metadata for a single loaded component (``modinfo``)."""
        with self._lock:
            entry = self._components.get(component_id)
            if entry is None:
                raise ComponentNotFoundError(f"Component {component_id!r} is not loaded")
            return entry.to_info(dependents=self._dependents_of(component_id))

    async def dispatch_http(self, component_id: str, subpath: str, request: Request) -> Response:
        """Forward a live HTTP request to the active version of ``component_id``."""
        with self._lock:
            entry = self._components.get(component_id)
            if entry is None:
                raise ComponentNotFoundError(f"Component {component_id!r} is not loaded")
            sub_app = entry.sub_app

        body = await request.body()
        normalized_path = "/" + subpath.lstrip("/")
        scope = dict(request.scope)
        scope["path"] = normalized_path
        scope["raw_path"] = normalized_path.encode("utf-8")
        scope["root_path"] = ""
        scope["app"] = sub_app

        body_sent = False

        async def receive() -> dict[str, Any]:
            nonlocal body_sent
            if not body_sent:
                body_sent = True
                return {"type": "http.request", "body": body, "more_body": False}
            return {"type": "http.disconnect"}

        status_code = 500
        raw_headers: list[tuple[bytes, bytes]] = []
        body_chunks: list[bytes] = []

        async def send(message: dict[str, Any]) -> None:
            nonlocal status_code, raw_headers
            msg_type = message.get("type")
            if msg_type == "http.response.start":
                status_code = int(message["status"])
                raw_headers = list(message.get("headers") or [])
            elif msg_type == "http.response.body":
                chunk = message.get("body") or b""
                if chunk:
                    body_chunks.append(chunk)

        await sub_app(scope, receive, send)

        response = Response(content=b"".join(body_chunks), status_code=status_code)
        for name, value in raw_headers:
            header_name = name.decode("latin-1")
            if header_name.lower() == "content-length":
                continue
            response.headers.append(header_name, value.decode("latin-1"))
        return response


class _ComponentPathRequest(BaseModel):
    path: str


def _http_error(exc: ComponentError) -> HTTPException:
    return HTTPException(
        status_code=exc.status_code,
        detail={"code": exc.code, "message": str(exc)},
    )


def build_component_router(manager: ComponentManager) -> APIRouter:
    """Build the FastAPI router for kernel-style component lifecycle and dispatch."""
    router = APIRouter(prefix="/api/v1/components", tags=["components"])

    @router.get("")
    def list_components() -> dict[str, Any]:
        return {
            "core_boot_id": manager.core_boot_id,
            "core_abi": manager.core_abi_version,
            "core_version": manager.core_version,
            "components": manager.list_components(),
        }

    @router.post("/load", status_code=201)
    def load_component(payload: _ComponentPathRequest = Body(...)) -> dict[str, Any]:
        try:
            info = manager.load_component(payload.path)
        except ComponentError as exc:
            raise _http_error(exc) from exc
        return {
            "ok": True,
            "core_boot_id": manager.core_boot_id,
            "component": info,
        }

    @router.api_route(
        "/ext/{component_id}/{subpath:path}",
        methods=["GET", "POST", "PUT", "DELETE"],
    )
    async def dispatch_component_route(
        component_id: str,
        subpath: str,
        request: Request,
    ) -> Response:
        try:
            return await manager.dispatch_http(component_id, subpath, request)
        except ComponentError as exc:
            raise _http_error(exc) from exc

    @router.api_route(
        "/ext/{component_id}",
        methods=["GET", "POST", "PUT", "DELETE"],
    )
    async def dispatch_component_root(component_id: str, request: Request) -> Response:
        try:
            return await manager.dispatch_http(component_id, "", request)
        except ComponentError as exc:
            raise _http_error(exc) from exc

    @router.get("/{component_id}")
    def get_component(component_id: str) -> dict[str, Any]:
        try:
            info = manager.get_component(component_id)
        except ComponentError as exc:
            raise _http_error(exc) from exc
        return {
            "core_boot_id": manager.core_boot_id,
            "component": info,
        }

    @router.post("/{component_id}/update")
    def update_component(
        component_id: str,
        payload: _ComponentPathRequest = Body(...),
    ) -> dict[str, Any]:
        try:
            info = manager.update_component(payload.path, expected_id=component_id)
        except ComponentError as exc:
            raise _http_error(exc) from exc
        return {
            "ok": True,
            "core_boot_id": manager.core_boot_id,
            "component": info,
        }

    @router.post("/{component_id}/unload")
    def unload_component(component_id: str) -> dict[str, Any]:
        try:
            manager.unload_component(component_id)
        except ComponentError as exc:
            raise _http_error(exc) from exc
        return {
            "ok": True,
            "unloaded": component_id,
            "core_boot_id": manager.core_boot_id,
        }

    return router
