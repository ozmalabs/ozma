#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
# Run under `unshare -Urn` with a free X display and a fresh output directory.
set -euo pipefail

fixture=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$fixture/../../.." && pwd)
if [[ -z ${C4_SETUP_UI:-} ]]; then : "${DISPLAY:?set DISPLAY to a free Xvfb display, e.g. :198}"; fi
py=${PYTHON:-python3}
export PLAYWRIGHT_BROWSERS_PATH=${PLAYWRIGHT_BROWSERS_PATH:-${XDG_CACHE_HOME:-$HOME/.cache}/ms-playwright}
mkdir -p "${1:?supply an output directory}"
cd "$1"
export PYTHONPATH="$repo/controller" PYTHONUNBUFFERED=1 PYTHONDONTWRITEBYTECODE=1
export XDG_CONFIG_HOME="$PWD/config" XDG_DATA_HOME="$PWD/data" XDG_CACHE_HOME="$PWD/cache"
export OZMA_APP_HOST_TOKEN=$("$py" -c 'import secrets; print(secrets.token_urlsafe(32))')
export OZMA_API_TOKEN=$("$py" -c 'import secrets; print(secrets.token_urlsafe(32))')
export OZMA_CONTROLLER_TOKEN="$OZMA_API_TOKEN"
if [[ -n ${C4_SETUP_UI:-} ]]; then
    : "${C4_LIVE_CONTROL_TEST:?Setup requires the isolated test node}"
    export C4_PASSWORD=$("$py" -c 'import secrets; print(secrets.token_urlsafe(32))')
fi

if [[ $(ip -o link show | wc -l) != 1 ]]; then
    echo 'Run this fixture in a network namespace with only loopback.' >&2
    exit 1
fi
ip link set lo up

cleanup() {
    if [[ -n ${publisher:-} ]]; then
        kill "$publisher" 2>/dev/null || true
        wait "$publisher" || true
    fi
    kill ${verifier:-} ${node:-} ${controller:-} ${page:-} ${relay:-} ${wm:-} ${xvfb:-} 2>/dev/null || true
    wait || true
}
trap cleanup EXIT

# Keep the server initialized between the readiness probe and the first client.
if [[ -n ${C4_SETUP_UI:-} ]]; then
    export XAUTHORITY="$PWD/authority"
    cookie=$("$py" -c 'import secrets;print(secrets.token_hex(16))')
    touch server.auth "$XAUTHORITY"
    xauth -f server.auth source - <<<"add :0 . $cookie"
    Xvfb -displayfd 3 -auth "$PWD/server.auth" -screen 0 640x480x24 -nolisten tcp -noreset 3>display >xvfb.log 2>&1 &
    xvfb=$!
    for _ in {1..100}; do [[ -s display ]] && break; sleep .05; done
    read -r number <display
    [[ $number =~ ^[0-9]+$ ]]
    export DISPLAY=:$number
    xauth source - <<<"add $DISPLAY . $cookie"
    unset cookie
else
    Xvfb "$DISPLAY" -screen 0 640x480x24 -nolisten tcp -noreset >xvfb.log 2>&1 &
    xvfb=$!
fi
for _ in {1..100}; do xdpyinfo >/dev/null 2>&1 && break; sleep .05; done
kill -0 "$xvfb"
xdpyinfo >/dev/null
if [[ -n ${C4_SETUP_UI:-} ]]; then xset r off; fi
"${WINDOW_MANAGER:-openbox}" >wm.log 2>&1 &
wm=$!

"$py" - <<'PY' >controller.log 2>&1 &
import json
import os
from pathlib import Path

import uvicorn
from api import build_app
from auth import AuthConfig
from ozma_apps import OzmaAppRegistry
from scenarios import ScenarioManager
from state import AppState

os.environ["OZMA_APP_HOST_PUBLISHERS"] = json.dumps([{
    "host": {"scope": "c4-loopback", "resource_id": "chromium-x11"},
    "app_id": "browser-scene", "token": os.environ.pop("OZMA_APP_HOST_TOKEN"),
}])
registry = OzmaAppRegistry()
registry.create_app(app_id="browser-scene", name="Browser scene", category="dashboard")
state = AppState(node_token_store_path="tokens.json")
options = {"auth_config": AuthConfig(enabled=False)}
if os.getenv("C4_SETUP_UI"):
    from transport import IdentityKeyPair
    from users import UserManager
    users = UserManager(Path("users.json"))
    users.create_user("viewer", "Fixture", os.environ.pop("C4_PASSWORD"), role="member")
    options = dict(auth_config=AuthConfig(enabled=True), user_manager=users,
                   jwt_keypair=IdentityKeyPair.generate())
app = build_app(state, ScenarioManager(Path("scenarios.json"), state),
                **options, app_registry=registry,
                node_api_token=os.environ["OZMA_API_TOKEN"])
uvicorn.run(app, host="127.0.0.1", port=7380)
PY
controller=$!
"$py" -m http.server 8080 --bind 127.0.0.1 --directory "$fixture" >page.log 2>&1 &
page=$!

for _ in {1..100}; do curl -fsS http://127.0.0.1:7380/health >/dev/null 2>&1 && break; sleep .1; done
if [[ -n ${C4_LIVE_CONTROL_TEST:-} ]]; then
    export C4_LIVE_CONTROL_DIR="$PWD"
    "$C4_LIVE_CONTROL_TEST" live_window_target_observes_handoff --ignored --nocapture >node.log 2>&1 &
else
    "$repo/target/debug/ozma-node" --name c4-window --profile desktop --capture-provider x11 \
        --x11-display "$DISPLAY" --x11-width 640 --x11-height 480 --x11-fps 30 \
        --input-provider fake-recording --webtransport-port 7443 --max-setup-sessions 2 \
        --register-url http://127.0.0.1:7380 \
        --register-host 127.0.0.1 --api-token "$OZMA_API_TOKEN" >node.log 2>&1 &
fi
node=$!
for _ in {1..100}; do
    if [[ -n ${C4_LIVE_CONTROL_TEST:-} ]]; then
        [[ -f listener.ready ]] && break
    else
        curl -fsS -H @- http://127.0.0.1:7382/api/v1/sessions/setup \
            <<<"Authorization: Bearer $OZMA_API_TOKEN" >node-binding.json 2>/dev/null && break
    fi
    sleep .1
done
if [[ -n ${C4_SETUP_UI:-} && ! -f listener.ready ]]; then
    grep -E '^(test result|thread |running |error:|could not open)' node.log >&2 || true
    exit 1
fi

"$py" - <<'PY' >relay.log 2>&1 &
import asyncio
import json
import os

try:
    from websockets.asyncio.client import connect
    from websockets.asyncio.server import serve
    header_key = "additional_headers"
except ImportError:
    from websockets.legacy.client import connect
    from websockets.legacy.server import serve
    header_key = "extra_headers"

async def forward(browser):
    headers = {"Authorization": "Bearer " + os.environ["OZMA_API_TOKEN"]}
    async with connect("ws://127.0.0.1:7382/api/v1/browser/scene/ws", **{header_key: headers}) as node:
        async for payload in browser:
            await node.send(payload)
            reply = await node.recv()
            record = json.loads(reply)
            if record["type"] == "error" or record.get("kind") in {"resource", "scene_commit"}:
                print(reply, flush=True)
            await browser.send(reply)

async def main():
    async with serve(forward, "127.0.0.1", 8081, origins=["http://127.0.0.1:8080"]):
        await asyncio.Future()

asyncio.run(main())
PY
relay=$!

producer_url='http://127.0.0.1:8080/?desktop-capture&scene-ws=ws://127.0.0.1:8081'
if [[ -n ${C4_LIVE_CONTROL_TEST:-} ]]; then producer_url+='&focus-probe'; fi
if [[ -n ${C4_SETUP_UI:-} ]]; then
    export C4_PICTURE_ID=$("$py" -c 'import secrets; print(secrets.randbits(32))')
    producer_url+="&setup-probe=$C4_PICTURE_ID"
fi
"$py" "$fixture/publish_app.py" --controller http://127.0.0.1:7380 --kiosk \
    --page "$producer_url" \
    >instance.json 2>publisher.log &
publisher=$!
for _ in {1..150}; do
    grep -qs 'instance_id' instance.json && break
    if ! kill -0 "$publisher" 2>/dev/null; then
        echo 'Browser scene publisher exited before registering; see publisher.log.' >&2
        exit 1
    fi
    sleep .1
done
if ! grep -q 'instance_id' instance.json; then
    echo 'Timed out waiting for browser scene publisher registration; see publisher.log.' >&2
    exit 1
fi
if [[ -n ${C4_SETUP_UI:-} ]]; then
    "$py" "$fixture/verify_setup.py" &
    verifier=$!
    while kill -0 "$verifier" 2>/dev/null; do
        if [[ -f restart.node ]]; then
            rm restart.node listener.ready
            kill -KILL "$node"
            wait "$node" 2>/dev/null || true
            "$C4_LIVE_CONTROL_TEST" live_window_target_observes_handoff --ignored --nocapture >restart.log 2>&1 &
            node=$!
            touch restarted
        fi
        sleep .1
    done
    wait "$verifier"
    unset verifier
    touch setup.done
    wait "$node"
elif [[ -n ${C4_LIVE_CONTROL_TEST:-} ]]; then
    touch publisher.ready
    "$py" "$fixture/verify_window.py" --instance instance.json --live-control \
        --web-client "${C4_WEB_CLIENT:-$repo/web/pkg}" --output evidence
    wait "$node"
else
    "$py" "$fixture/verify_window.py" --instance instance.json \
        --scene-client "$repo/target/debug/examples/scene_rgba" --web-client "$repo/web/pkg" --output evidence
fi
