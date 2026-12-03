# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Opt-in publication of read-only runtime snapshots by configured app hosts."""

import os
import re
from secrets import compare_digest
from typing import Annotated

from fastapi import APIRouter, Depends, HTTPException, Request, Response
from pydantic import BaseModel, ConfigDict, Field, SecretStr, TypeAdapter, ValidationError

if __package__:
    from .app_identity import AppInstanceRef, LogicalId, ResourceRef
    from .ozma_apps import APP_ID_RE, OzmaAppError, OzmaAppRegistry, _http_err
else:
    from app_identity import AppInstanceRef, LogicalId, ResourceRef
    from ozma_apps import APP_ID_RE, OzmaAppError, OzmaAppRegistry, _http_err


APP_HOST_PATH = "/api/v1/app-host/instances"
_SNAPSHOT_LIMIT = 64 * 1024


class _Publisher(BaseModel):
    model_config = ConfigDict(extra="forbid")

    host: ResourceRef
    app_id: LogicalId
    token: SecretStr


class _TextNode(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, allow_inf_nan=False)

    id: LogicalId
    label: str = Field(max_length=128)
    value: str | int | float | bool


class _Snapshot(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    revision: int = Field(ge=1, le=2**53 - 1)
    nodes: list[_TextNode] = Field(max_length=128)


def build_app_host_router(registry: OzmaAppRegistry) -> APIRouter | None:
    raw = os.environ.get("OZMA_APP_HOST_PUBLISHERS")
    if not raw:
        return None
    try:
        publishers = TypeAdapter(list[_Publisher]).validate_json(raw)
        tokens = [publisher.token.get_secret_value() for publisher in publishers]
        owners = {(publisher.host, publisher.app_id) for publisher in publishers}
        if len(set(tokens)) != len(tokens) or len(owners) != len(publishers) or any(
            not APP_ID_RE.fullmatch(publisher.app_id) or not re.fullmatch(r"[A-Za-z0-9_-]{43,128}", token)
            for publisher, token in zip(publishers, tokens)
        ):
            raise ValueError
    except (ValidationError, ValueError):
        raise ValueError("invalid OZMA_APP_HOST_PUBLISHERS configuration") from None
    if not publishers:
        return None

    router = APIRouter(prefix=APP_HOST_PATH, tags=["app-host"])

    def authenticate(request: Request) -> _Publisher:
        scheme, _, token = request.headers.get("Authorization", "").partition(" ")
        owner = None
        if scheme.lower() == "bearer" and token.isascii() and len(token) <= 128:
            for publisher in publishers:
                if compare_digest(token, publisher.token.get_secret_value()):
                    owner = publisher
        if owner is None:
            raise HTTPException(401, "App host authentication required", headers={"WWW-Authenticate": "Bearer"})
        return owner

    async def snapshot(request: Request) -> _Snapshot:
        raw = bytearray()
        async for chunk in request.stream():
            if len(raw) + len(chunk) > _SNAPSHOT_LIMIT:
                raise HTTPException(413, "App host snapshot exceeds 64 KiB")
            raw.extend(chunk)
        try:
            payload = _Snapshot.model_validate_json(raw)
        except ValidationError:
            raise HTTPException(422, "Invalid app host snapshot") from None
        if len({node.id for node in payload.nodes}) != len(payload.nodes):
            raise HTTPException(422, "Duplicate app host node ID")
        return payload

    def publish(owner: _Publisher, payload: _Snapshot, instance_id: str | None = None) -> AppInstanceRef:
        try:
            return registry.publish_host_snapshot(
                owner.app_id, owner.host,
                [dict(node.model_dump(), role="text") for node in payload.nodes],
                payload.revision, instance_id=instance_id,
            )
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.post("", status_code=201)
    def create(
        owner: Annotated[_Publisher, Depends(authenticate)],
        payload: Annotated[_Snapshot, Depends(snapshot)],
    ) -> AppInstanceRef:
        return publish(owner, payload)

    @router.put("/{instance_id}")
    def update(
        instance_id: LogicalId,
        owner: Annotated[_Publisher, Depends(authenticate)],
        payload: Annotated[_Snapshot, Depends(snapshot)],
    ) -> AppInstanceRef:
        return publish(owner, payload, instance_id)

    @router.delete("/{instance_id}", status_code=204)
    def retire(instance_id: LogicalId, owner: Annotated[_Publisher, Depends(authenticate)]) -> Response:
        registry.retire_host_runtime(AppInstanceRef(app_id=owner.app_id, host=owner.host, instance_id=instance_id))
        return Response(status_code=204)

    return router
