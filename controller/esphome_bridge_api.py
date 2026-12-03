"""Administrative enrollment, status, and explicitly granted ESPHome actions."""
from __future__ import annotations

from collections.abc import Callable
from typing import Any

from fastapi import APIRouter, HTTPException, Request
from pydantic import BaseModel, ConfigDict, Field

try:
    from esphome_bridge import ActionConflict, AioEsphomeNativeApiClient, ReadOnlyBridge
except ImportError:
    from .esphome_bridge import ActionConflict, AioEsphomeNativeApiClient, ReadOnlyBridge


class EnrollmentRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")
    device_id: str = Field(min_length=1, max_length=128, pattern=r"^[A-Za-z0-9_.:-]+$")
    address: str = Field(min_length=1, max_length=253)
    credential: str = Field(min_length=1, max_length=256, repr=False)
    port: int = Field(default=6053, ge=1, le=65535)


def build_router(
    bridge: ReadOnlyBridge | None = None,
    *,
    require_scope: Callable[[Request, str], Any],
) -> APIRouter:
    """Build routes; enrollment and outbound connection require admin scope.

    ``require_scope`` is supplied by controller/api.py to reuse its existing
    auth context and scope policy. Credentials are accepted only in the POST
    body, stored in the bridge, and never returned by these routes.
    """
    router = APIRouter(prefix="/api/v1/esphome", tags=["ESPHome bridge"])
    active = bridge or ReadOnlyBridge(
        lambda address, credential: AioEsphomeNativeApiClient(address, credential)
    )

    @router.post("/devices", status_code=201)
    async def enroll(request: Request, body: EnrollmentRequest) -> dict[str, Any]:
        require_scope(request, "admin")
        try:
            active.enroll(body.device_id, body.address, body.credential, body.port)
        except ValueError as exc:
            raise HTTPException(409, str(exc)) from None
        except OSError:
            raise HTTPException(503, "ESPHome enrollment storage is unavailable") from None
        return {"device_id": body.device_id, "status": "disconnected"}

    @router.post("/devices/{device_id}/connect")
    async def connect(request: Request, device_id: str) -> dict[str, Any]:
        require_scope(request, "admin")
        try:
            return await active.reconnect(device_id, attempts=3)
        except KeyError:
            raise HTTPException(404, "ESPHome device is not enrolled") from None
        except PermissionError:
            raise HTTPException(502, "ESPHome authentication failed") from None
        except Exception:
            raise HTTPException(502, "ESPHome discovery failed") from None

    @router.get("/devices/{device_id}")
    async def status(request: Request, device_id: str) -> dict[str, Any]:
        require_scope(request, "read")
        try:
            return active.status(device_id)
        except KeyError:
            raise HTTPException(404, "ESPHome device is not enrolled") from None

    @router.post("/devices/{device_id}/entities/{entity_key:path}/action")
    async def action(request: Request, device_id: str, entity_key: str) -> dict[str, Any]:
        # Entity-level permission is checked before validating or dispatching
        # the action, and the device backend never sees a denied request.
        scope_result = require_scope(request, f"esphome.action:{device_id}:{entity_key}")
        body = await request.json()
        if not isinstance(body, dict):
            raise HTTPException(422, "action body must be an object")
        family = entity_key.partition(":")[0]
        if family == "switch" and set(body) == {"state"}:
            value = body["state"]
        elif family == "number" and set(body) == {"value"}:
            value = body["value"]
        elif family == "button" and not body:
            value = None
        else:
            raise HTTPException(422, "action body does not match the ESPHome entity family")
        request_id = request.headers.get("idempotency-key", "")
        caller_id = _caller_id(scope_result, request)
        try:
            return await active.action(
                device_id, entity_key, value, caller_id=caller_id,
                request_id=request_id,
            )
        except KeyError as exc:
            raise HTTPException(404, "ESPHome device or entity is not enrolled") from None
        except ActionConflict as exc:
            raise HTTPException(409, str(exc)) from None
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from None
        except ConnectionError:
            raise HTTPException(503, "ESPHome command delivery is unavailable or uncertain") from None
        except Exception:
            raise HTTPException(503, "ESPHome action failed") from None

    return router


def _caller_id(scope_result: Any, request: Request) -> str:
    """Use the authenticated principal identity for request deduplication."""
    for candidate in (
        getattr(scope_result, "user_id", ""),
        getattr(scope_result, "id", ""),
        getattr(getattr(request.state, "auth", None), "user_id", ""),
    ):
        if isinstance(candidate, str) and candidate:
            return candidate
    auth = getattr(request.state, "auth", None)
    method = getattr(auth, "auth_method", "authenticated")
    source = getattr(auth, "source_ip", "unknown")
    return f"{method}:{source}"
