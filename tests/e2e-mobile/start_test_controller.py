# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Lightweight live Controller test server for Android E2E (`e2e-inc/e2e`).

Mounts ``controller/mobile_enrollment.py``'s router with
``require_device_integrity=False``, seeds a minimal ``/api/v1/nodes`` fleet
(Milk-V Duo S and Raspberry Pi), exposes ``/healthz``, and generates an initial
``ozma-enroll://v1/...`` token when launched on ``127.0.0.1:7380``.
"""

from __future__ import annotations

import os
import sys
from pathlib import Path
from typing import Any

from fastapi import FastAPI, Request

_REPO_ROOT = Path(__file__).resolve().parents[2]
_CONTROLLER_DIR = str(_REPO_ROOT / "controller")
if _CONTROLLER_DIR not in sys.path:
    sys.path.insert(0, _CONTROLLER_DIR)

from auth import ALL_SCOPES, AuthContext  # noqa: E402
from mobile_enrollment import MobileEnrollmentManager, build_router  # noqa: E402

DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 7380

_SEEDED_NODES: list[dict[str, Any]] = [
    {
        "id": "milkv-duo-s-01",
        "name": "Milk-V Duo S",
        "machine_class": "milkv-duo-s",
        "hardware_target": "milkv_duo_s",
        "status": "online",
        "hid_active": True,
        "ip": "10.200.0.10",
        "displays": [{"index": 0, "width": 1920, "height": 1080, "name": "HDMI-0"}],
    },
    {
        "id": "rpi-workstation-01",
        "name": "Raspberry Pi 5",
        "machine_class": "raspberry-pi",
        "hardware_target": "raspberry_pi_5",
        "status": "online",
        "hid_active": False,
        "ip": "10.200.0.11",
        "displays": [{"index": 0, "width": 1920, "height": 1080, "name": "HDMI-0"}],
    },
    {
        "id": "doorbell-front-01",
        "name": "Front Doorbell",
        "machine_class": "doorbell",
        "hardware_target": "android_phone",
        "status": "online",
        "hid_active": False,
        "ip": "10.202.0.20",
        "displays": [{"index": 0, "width": 1080, "height": 1920, "name": "Doorbell-0"}],
    },
]


def create_e2e_app(
    *,
    controller_endpoint: str = "http://10.0.2.2:7380",
    user_id: str = "e2e-user",
) -> FastAPI:
    """Create a FastAPI app configured for Android E2E testing."""
    manager = MobileEnrollmentManager(
        controller_endpoint=controller_endpoint,
        require_device_integrity=False,
    )
    manager.register_phone_node(
        device_id="doorbell-front-01",
        mesh_ip="10.202.0.20",
        capabilities={"camera": True, "microphone": True, "speaker": True, "doorbell": True},
        ports=[{"port": 8443, "protocol": "https"}],
        connection="wireguard",
        vendor="Ozma Doorbell",
    )
    initial_token = manager.create_enrollment_token(user_id=user_id, endpoint=controller_endpoint)

    app = FastAPI(title="Ozma E2E Test Controller")
    app.state.mobile_manager = manager
    app.state.initial_enrollment_token = initial_token

    @app.middleware("http")
    async def inject_e2e_auth(request: Request, call_next: Any) -> Any:
        request.state.auth = AuthContext(
            authenticated=True,
            scopes=ALL_SCOPES,
            source_ip=request.client.host if request.client else DEFAULT_HOST,
            auth_method="none",
            user_id=user_id,
        )
        return await call_next(request)

    @app.get("/healthz")
    def healthz() -> dict[str, Any]:
        return {"ok": True, "status": "ok"}

    @app.get("/api/v1/nodes")
    def list_nodes() -> dict[str, Any]:
        return {
            "nodes": [dict(node) for node in _SEEDED_NODES],
            "active_node_id": _SEEDED_NODES[0]["id"],
        }

    app.include_router(build_router(manager))
    return app


def main() -> None:
    import uvicorn

    host = os.environ.get("OZMA_E2E_CONTROLLER_HOST", DEFAULT_HOST)
    port = int(os.environ.get("OZMA_E2E_CONTROLLER_PORT", str(DEFAULT_PORT)))
    app = create_e2e_app(controller_endpoint=f"http://10.0.2.2:{port}")
    qr_uri = app.state.initial_enrollment_token["qr_uri"]
    print(f"Ozma E2E Test Controller listening on http://{host}:{port}", flush=True)
    print(f"Enrollment URI: {qr_uri}", flush=True)
    uvicorn.run(app, host=host, port=port, log_level="info")


if __name__ == "__main__":
    main()
