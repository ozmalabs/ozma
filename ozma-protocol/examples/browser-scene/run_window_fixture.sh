#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
# Run under `unshare -Urn` with a free X display and a fresh output directory.
set -euo pipefail

fixture=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$fixture/../../.." && pwd)
: "${DISPLAY:?set DISPLAY to a free Xvfb display, e.g. :198}"
py=${PYTHON:-python3}
export PLAYWRIGHT_BROWSERS_PATH=${PLAYWRIGHT_BROWSERS_PATH:-${XDG_CACHE_HOME:-$HOME/.cache}/ms-playwright}
mkdir -p "${1:?supply an output directory}"
cd "$1"
export PYTHONPATH="$repo/controller" PYTHONUNBUFFERED=1 PYTHONDONTWRITEBYTECODE=1
export XDG_CONFIG_HOME="$PWD/config" XDG_DATA_HOME="$PWD/data" XDG_CACHE_HOME="$PWD/cache"
export OZMA_APP_HOST_TOKEN=$("$py" -c 'import secrets; print(secrets.token_urlsafe(32))')
export OZMA_API_TOKEN=$("$py" -c 'import secrets; print(secrets.token_urlsafe(32))')
export OZMA_CONTROLLER_TOKEN="$OZMA_API_TOKEN"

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
    kill ${node:-} ${controller:-} ${page:-} ${relay:-} ${wm:-} ${xvfb:-} 2>/dev/null || true
    wait || true
}
trap cleanup EXIT

# Keep the server initialized between the readiness probe and the first client.
Xvfb "$DISPLAY" -screen 0 640x480x24 -nolisten tcp -noreset >xvfb.log 2>&1 &
xvfb=$!
for _ in {1..100}; do xdpyinfo >/dev/null 2>&1 && break; sleep .05; done
kill -0 "$xvfb"
xdpyinfo >/dev/null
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
app = build_app(state, ScenarioManager(Path("scenarios.json"), state),
                auth_config=AuthConfig(enabled=False), app_registry=registry,
                node_api_token=os.environ["OZMA_API_TOKEN"])
uvicorn.run(app, host="127.0.0.1", port=7380)
PY
controller=$!
"$py" -m http.server 8080 --bind 127.0.0.1 --directory "$fixture" >page.log 2>&1 &
page=$!

for _ in {1..100}; do curl -fsS http://127.0.0.1:7380/api/v1/apps >/dev/null 2>&1 && break; sleep .1; done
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
    if [[ -n ${C4_LIVE_CONTROL_TEST:-} && -f listener.ready ]]; then break; fi
    curl -fsS -H "Authorization: Bearer $OZMA_API_TOKEN" http://127.0.0.1:7382/api/v1/sessions/setup \
        >node-binding.json 2>/dev/null && break
    sleep .1
done

"$py" - <<'PY' >relay.log 2>&1 &
import asyncio
import json
import os

from websockets.asyncio.client import connect
from websockets.asyncio.server import serve

async def forward(browser):
    headers = {"Authorization": "Bearer " + os.environ["OZMA_API_TOKEN"]}
    async with connect("ws://127.0.0.1:7382/api/v1/browser/scene/ws", additional_headers=headers) as node:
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
if [[ -n ${C4_LIVE_CONTROL_TEST:-} ]]; then
    touch publisher.ready
    "$py" "$fixture/verify_window.py" --instance instance.json --live-control \
        --web-client "${C4_WEB_CLIENT:-$repo/web/pkg}" --output evidence
    wait "$node"
else
    "$py" "$fixture/verify_window.py" --instance instance.json \
        --scene-client "$repo/target/debug/examples/scene_rgba" --web-client "$repo/web/pkg" --output evidence
fi
