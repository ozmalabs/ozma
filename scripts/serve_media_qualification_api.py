#!/usr/bin/env python3
"""Run the media compatibility API without starting unrelated controller services.

This qualification server is loopback-only, requires the private member fixture,
and uses the same media index, provider credentials, source roots, and
compatibility database as the media qualification environment.
"""

from __future__ import annotations

import argparse
import ipaddress
import os
from pathlib import Path
import sys

REPOSITORY_DIR = Path(__file__).resolve().parents[1]
CONTROLLER_DIR = REPOSITORY_DIR / "controller"
if str(REPOSITORY_DIR) not in sys.path:
    sys.path.insert(0, str(REPOSITORY_DIR))
if str(CONTROLLER_DIR) not in sys.path:
    sys.path.insert(0, str(CONTROLLER_DIR))

from api import build_app
from auth import AuthConfig, load_jwt_keypair
from jellyfin_compat import JellyfinCompatibilityRuntime
from scenarios import ScenarioManager
from state import AppState
from stream import StreamManager
from users import UserManager


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=18765)
    parser.add_argument("--jwt-key-path")
    parser.add_argument("--master-key-path")
    args = parser.parse_args()
    try:
        if not ipaddress.ip_address(args.host).is_loopback:
            parser.error("The qualification API must bind to a loopback address.")
    except ValueError:
        parser.error("The qualification API host must be a loopback IP address.")
    if not 1 <= args.port <= 65535:
        parser.error("The qualification API port must be between 1 and 65535.")
    if bool(args.jwt_key_path) != bool(args.master_key_path):
        parser.error("Pass both --jwt-key-path and --master-key-path for isolated JWT signing.")

    users_value = os.environ.get("OZMA_MEDIA_QUALIFICATION_USERS_PATH", "").strip()
    compat_value = os.environ.get("OZMA_JELLYFIN_COMPAT_DB", "").strip()
    if not users_value or not compat_value:
        parser.error(
            "Set OZMA_MEDIA_QUALIFICATION_USERS_PATH and "
            "OZMA_JELLYFIN_COMPAT_DB to private qualification files."
        )
    users_path = Path(users_value).expanduser()
    compat_path = Path(compat_value).expanduser()
    if not users_path.is_absolute() or not compat_path.is_absolute():
        parser.error("Qualification state paths must be absolute.")
    for path in (users_path, compat_path):
        if path.parent.stat().st_mode & 0o077:
            parser.error(f"Qualification state directory is not private: {path.parent}")

    jwt_keypair = None
    if args.jwt_key_path:
        jwt_path = Path(args.jwt_key_path).expanduser()
        master_path = Path(args.master_key_path).expanduser()
        if not jwt_path.is_absolute() or not master_path.is_absolute():
            parser.error("Qualification signing key paths must be absolute.")
        for path in (jwt_path, master_path):
            if path.parent.stat().st_mode & 0o077:
                parser.error(f"Qualification signing key directory is not private: {path.parent}")
        try:
            jwt_keypair = load_jwt_keypair(jwt_path, master_key_path=master_path)
        except (OSError, ValueError, RuntimeError) as exc:
            parser.error(f"Could not load isolated qualification signing keys: {type(exc).__name__}")

    users = UserManager(users_path)
    members = users.list_users()
    if len(members) != 1 or members[0].role != "member":
        parser.error("The private user file must contain exactly one member account.")
    if os.environ.get("OZMA_AUTH", "").strip().lower() not in {"1", "true", "yes", "on"}:
        parser.error("OZMA_AUTH=1 is required for the compatibility facade.")
    if os.environ.get("OZMA_JELLYFIN_COMPAT", "").strip().lower() not in {
        "1", "true", "yes", "on",
    }:
        parser.error("OZMA_JELLYFIN_COMPAT=1 is required.")

    compat = JellyfinCompatibilityRuntime(
        user_manager=users,
        database_path=compat_path,
        server_name=os.environ.get("OZMA_JELLYFIN_COMPAT_SERVER_NAME", "Ozma"),
    )
    state = AppState()
    private_dir = users_path.parent
    app = build_app(
        state,
        ScenarioManager(private_dir / "qualification-scenarios.json", state),
        streams=StreamManager(state, static_dir=private_dir / "streams"),
        auth_config=AuthConfig(enabled=True),
        user_manager=users,
        jellyfin_compat_runtime=compat,
        jwt_keypair=jwt_keypair,
    )

    import uvicorn

    uvicorn.run(app, host=args.host, port=args.port, access_log=False, log_level="info")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
