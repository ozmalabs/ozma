#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Dump the controller's FastAPI OpenAPI schema deterministically.

The mobile client generates its REST types from this file.  Generation is
route-shape only: no controller managers need real hardware, credentials, or
optional Python dependencies.  ``build_app`` constructs the same in-memory
fake state the unit tests use, then ``app.openapi()`` inspects the routes.

Run from anywhere:

    python3 scripts/gen-controller-openapi.py

Output: ``docs/openapi-controller.json`` (sorted keys, two-space indent).
"""

from __future__ import annotations

import json
import os
import re
import sys
import tempfile
import warnings
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
CONTROLLER_DIR = REPO_ROOT / "controller"
OUTPUT = REPO_ROOT / "docs" / "openapi-controller.json"


def _openapi_routes(app):
    """Yield the APIRoutes or effective included routes used by OpenAPI."""
    from fastapi import routing

    contexts = getattr(routing, 'iter_route_contexts', None)
    if contexts is None:  # FastAPI 0.135.3 flattens includes into app.routes.
        yield from (route for route in app.routes if isinstance(route, routing.APIRoute))
        return
    # Lazy includes can mount the same router under several prefixes. Update
    # each cached effective route, never the shared original behind an include.
    for context in contexts(app.routes):
        if isinstance(context.original_route, routing.APIRoute):
            yield context._effective_route


def _stabilise_operation_ids(app) -> None:
    """Make operation IDs independent of Python's randomized set order.

    FastAPI derives IDs from a route's ``methods`` set.  Routes registered with
    several methods (``api_route(..., methods=[...])``) therefore get a
    different ID on every interpreter start.  Recompute those IDs from the
    sorted method list, keeping FastAPI's name+path format for the rest.
    """
    for route in _openapi_routes(app):
        if route.operation_id:
            continue
        base = re.sub(r"\W", "_", f"{route.name}{route.path_format}")
        method = sorted(m.lower() for m in (route.methods or ()))[0]
        unique_id = f"{base}_{method}"
        route.operation_id = unique_id
        # FastAPI bakes the (randomly ordered) unique ID into the implicit
        # response field name, which becomes the schema title.
        route.unique_id = unique_id
        if route.response_field is not None:
            route.response_field.name = f"Response_{unique_id}"
        for status_code, field in route.response_fields.items():
            field.name = f"Response_{status_code}_{unique_id}"


def _dedupe_operation_ids(spec: dict) -> None:
    """Give every path/method pair a unique, deterministic operation ID.

    FastAPI emits one ``operationId`` per route, so ``api_route`` handlers that
    accept several methods repeat it for each method.  That is invalid for
    code generators, which key operations by ID.
    """
    methods = {"get", "post", "put", "patch", "delete", "head", "options"}
    groups: dict[str, list[tuple[str, str, dict]]] = {}
    for path in sorted(spec.get("paths", {})):
        for method in sorted(spec["paths"][path]):
            if method not in methods:
                continue
            operation = spec["paths"][path][method]
            groups.setdefault(operation.get("operationId", ""), []).append(
                (path, method, operation)
            )

    reserved = set(groups)
    used: set[str] = set()
    for operation_id in sorted(groups):
        entries = groups[operation_id]
        if len(entries) == 1:
            used.add(operation_id)
            continue
        for _path, method, operation in entries:
            candidate = f"{operation_id}_{method}"
            while candidate in used or candidate in reserved:
                candidate += "_"
            operation["operationId"] = candidate
            used.add(candidate)


def _build_spec() -> dict:
    # GraphQL adds routes only when opted in; force it off so the committed
    # document does not depend on the developer's shell environment.
    os.environ.pop("OZMA_GRAPHQL", None)

    sys.path.insert(0, str(REPO_ROOT))
    sys.path.insert(0, str(CONTROLLER_DIR))
    # Import after sys.path is set: controller modules import each other by
    # flat names (``from state import AppState``) and also use package-qualified
    # integration imports (``from controller.net_integrations...``).
    from api import build_app
    from scenarios import ScenarioManager
    from state import AppState

    # AppState and several managers persist small JSON files relative to the
    # process cwd.  A scratch directory keeps the checkout clean and keeps
    # absolute temp paths out of the schema.
    with tempfile.TemporaryDirectory(prefix="ozma-openapi-") as tmp:
        previous = Path.cwd()
        os.chdir(tmp)
        try:
            state = AppState(node_token_store_path=Path(tmp) / "node-tokens.json")
            scenarios = ScenarioManager(Path(tmp) / "scenarios.json", state)
            app = build_app(state, scenarios)
            _stabilise_operation_ids(app)
            spec = app.openapi()
            _dedupe_operation_ids(spec)
            return spec
        finally:
            os.chdir(previous)


def main() -> int:
    # Duplicate operation IDs in legacy routes are warnings, not failures.
    warnings.filterwarnings("ignore", message="Duplicate Operation ID.*")

    spec = _build_spec()
    text = json.dumps(spec, indent=2, sort_keys=True, ensure_ascii=False) + "\n"
    OUTPUT.parent.mkdir(parents=True, exist_ok=True)
    OUTPUT.write_text(text, encoding="utf-8")

    methods = {"get", "post", "put", "patch", "delete"}
    operations = sum(
        1
        for item in spec.get("paths", {}).values()
        for method in item
        if method in methods
    )
    schemas = len(spec.get("components", {}).get("schemas", {}))
    print(
        f"wrote {OUTPUT.relative_to(REPO_ROOT)}: "
        f"{len(spec.get('paths', {}))} paths, {operations} operations, "
        f"{schemas} schemas"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
