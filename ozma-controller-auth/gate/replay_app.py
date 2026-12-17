# SPDX-License-Identifier: AGPL-3.0-only
"""The C0 core boot as an ASGI app, for the C1 gate (``replay_app:app``).

Builds the Python controller exactly as the C0 harness's in-process target
does (``core_replay.PythonTarget._boot``: ``AppState`` with the token store,
``load_jwt_keypair``, ``AuthConfig``, ``UserManager`` with main.py's
first-run admin migration, ``ScenarioManager.start`` with the file watcher
cancelled, then ``api.build_app``), so the gate compares the same
application the baselines were recorded from. The difference to the
harness: it is served over a socket, through ``ozma-controller --core-auth``
(``--legacy-asgi-app replay_app:app``) or directly by uvicorn, and its
lifespan runs, so the event pump feeds ``/api/v1/events``.

The working directory is the controller directory (the module itself is
found through ``PYTHONPATH``): ``users.json``,
``node_tokens.json``, ``scenarios.json``, ``mesh_network.json`` and
``state/controller-{jwt,master}.key`` live there, where the core looks for
them. Configuration comes from the environment as in main.py:
``OZMA_AUTH``, ``OZMA_AUTH_PASSWORD_HASH`` (set by the core) or
``OZMA_AUTH_PASSWORD``, ``OZMA_NODE_API_TOKEN``; ``OZMA_REPLAY_CONTROLLER``
is the controller source directory.
"""
import asyncio
import contextlib
import io
import logging
import os
import sys
from pathlib import Path

HERE = Path.cwd()
sys.path.insert(0, os.environ["OZMA_REPLAY_CONTROLLER"])
sys.dont_write_bytecode = True
logging.disable(logging.CRITICAL)

with contextlib.redirect_stdout(io.StringIO()):
    import mesh_network  # noqa: E402
    from api import build_app  # noqa: E402
    from auth import AuthConfig, hash_password, load_jwt_keypair  # noqa: E402
    from scenarios import ScenarioManager  # noqa: E402
    from state import AppState  # noqa: E402
    from users import UserManager  # noqa: E402

enabled = os.environ.get("OZMA_AUTH", "0").lower() in ("1", "true", "yes")
node_api_token = os.environ.get("OZMA_NODE_API_TOKEN", "")
password_hash = os.environ.get("OZMA_AUTH_PASSWORD_HASH", "")
if not password_hash and enabled and os.environ.get("OZMA_AUTH_PASSWORD"):
    password_hash = hash_password(os.environ["OZMA_AUTH_PASSWORD"])

mesh_network.CONFIG_PATH = HERE / "mesh_network.json"
with contextlib.redirect_stdout(io.StringIO()):
    state = AppState(node_token_store_path=HERE / "node_tokens.json")
    state.node_api_token = node_api_token
    jwt_keypair = load_jwt_keypair(HERE / "state" / "controller-jwt.key",
                                   master_key_path=HERE / "state" / "controller-master.key")
    scenarios = ScenarioManager(HERE / "scenarios.json", state)
    auth_cfg = AuthConfig(enabled=enabled)
    if password_hash:
        auth_cfg.password_hash = password_hash
    users = UserManager(HERE / "users.json")
    if auth_cfg.enabled and not users.has_users() and auth_cfg.password_hash:
        users.create_user_with_hash(username="admin", display_name="Admin",
                                    password_hash=auth_cfg.password_hash, role="owner")
    state.user_manager = users

    async def _start_scenarios():
        await scenarios.start()
        if scenarios._watch_task is not None:
            scenarios._watch_task.cancel()

    try:
        asyncio.get_running_loop()
    except RuntimeError:
        asyncio.run(_start_scenarios())
    else:
        # uvicorn imports the app inside its event loop: start on a thread,
        # as the harness starts it on a loop of its own.
        import threading
        t = threading.Thread(target=lambda: asyncio.run(_start_scenarios()))
        t.start()
        t.join()
    app = build_app(state, scenarios, auth_config=auth_cfg, user_manager=users,
                    node_api_token=node_api_token, jwt_keypair=jwt_keypair)
