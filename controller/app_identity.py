# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Controller JSON projections of the experimental C1 app/display references."""

from __future__ import annotations

import json
from typing import Annotated

from pydantic import AfterValidator, BaseModel, ConfigDict, Field


def _validate_id(value: str) -> str:
    if not value.strip() or any(ord(char) < 32 for char in value):
        raise ValueError("expected a non-empty logical identifier without control characters")
    return value


LogicalId = Annotated[str, Field(min_length=1, max_length=128), AfterValidator(_validate_id)]


class ResourceRef(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    scope: LogicalId
    resource_id: LogicalId


class AppInstanceRef(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    app_id: LogicalId
    host: ResourceRef
    instance_id: LogicalId

    def graph_id(self, window_id: str | None = None) -> str:
        parts = [self.app_id, self.host.scope, self.host.resource_id, self.instance_id]
        if window_id is None:
            return "app-instance:" + json.dumps(parts, separators=(",", ":"))
        return "window-instance:" + json.dumps([*parts, window_id], separators=(",", ":"))


class WindowRef(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    instance: AppInstanceRef
    window_id: LogicalId


class PresentationBinding(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    window: WindowRef
    binding_id: LogicalId
    receiver: ResourceRef
    display_id: LogicalId
