#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
# Run inside the heavy slot. Supply an external private build/evidence root.
set -euo pipefail
umask 077
cd "$(dirname "$0")/../../.."
root=$(realpath -m "${1:?external output directory}")
[[ $root != "$PWD" && $root != "$PWD/"* ]]
mkdir -p "$root"
export CARGO_BUILD_JOBS=3 CARGO_TARGET_DIR="${C4_PRIVATE_TARGET:-$root/target}" CARGO_PROFILE_TEST_DEBUG=0
case ${2:-setup} in
    setup) ;;
    lifecycle) export C4_LIFECYCLE=1 ;;
    *) echo 'Expected setup or lifecycle' >&2; exit 2 ;;
esac
export PYTHON=${PYTHON:-python3}
bindgen=${WASM_BINDGEN:-/tmp/opencode/ozma-bindgen-cli/bin/wasm-bindgen}
modules=${UI_MODULES:-../../ozma-integration-20261218/controller/ui/node_modules}
stage=${C4_STAGE:-../../../ozma-c4-stage-isolated}
stage=$(realpath "$stage")
export C4_CHROMIUM=${C4_CHROMIUM:-$stage/browsers/chromium-1255/chrome-linux64/chrome}
export WINDOW_MANAGER=${WINDOW_MANAGER:-$stage/wm/usr/bin/openbox}
node=${NODE:-$("$PYTHON" -c 'import pathlib,playwright;print(pathlib.Path(playwright.__file__).parent/"driver/node")')}
test -x "$C4_CHROMIUM" && test -x "$WINDOW_MANAGER" || exit 2
fixture=ozma-protocol/examples/browser-scene
repo=$(mktemp -d "$root/build.XXXXXX")
scratch=$(mktemp -d /tmp/opencode/c4.XXXXXX)
trap 'rm -rf "$scratch" "$repo"' EXIT
mkdir -p "$repo/${fixture%/*}" "$repo/controller/ui"
cp -a "$fixture" "$repo/$fixture"
cp -a controller/{*.py,static} "$repo/controller/"
for dir in controller/*/; do
    [[ $dir == controller/ui/ || $dir == controller/static/ || $dir == controller/__pycache__/ ]] || cp -a "$dir" "$repo/controller/"
done
ln -s "$PWD/sdk" "$repo/sdk"
cp -a controller/ui/{src,public,index.html,*.json,*.ts,*.js} "$repo/controller/ui/"
if [[ -n ${C4_BASELINE_VIEWER:-} ]]; then
    # Use only the saved v1 viewer for a paired diagnostic in private staging.
    test -n "${C4_LIFECYCLE:-}"
    cp "$C4_BASELINE_VIEWER" "$repo/controller/ui/src/pages/SetupViewer.tsx"
fi
cp -a "$modules" "$repo/controller/ui/node_modules"
(cd "$repo/controller/ui" && "$node" node_modules/vite/bin/vite.js build --logLevel error)
RUSTFLAGS='--cfg=web_sys_unstable_apis' cargo build --locked --offline -p ozma-web --target wasm32-unknown-unknown --release
"$bindgen" --target web --out-dir "$repo/web/pkg" "$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/ozma_web.wasm"
cargo test --locked --offline -p ozma-node --test scene_reconnect --no-run --message-format=json >"$repo/build.jsonl"
export C4_LIVE_CONTROL_TEST=$("$PYTHON" -c 'import json,sys; print(next(m["executable"] for m in map(json.loads,sys.stdin) if m.get("executable") and m["target"]["name"]=="scene_reconnect"))' <"$repo/build.jsonl")
test -x "$C4_LIVE_CONTROL_TEST"
if [[ -n ${C4_LIFECYCLE:-} ]]; then
    # Run each synthetic transport check alone, with no external interfaces.
    for test in scene_reconnect_gets_fresh_resource_and_same_placement setup_handoff::locally_handoffs_input_between_normal_setup_connections; do
        timeout 75 unshare -Urn bash -ec 'ip link set lo up; exec "$1" --exact "$2"' _ "$C4_LIVE_CONTROL_TEST" "$test" >"$root/$test.log"
        grep -F "test $test ... ok" "$root/$test.log"
    done
fi
export LD_LIBRARY_PATH="$stage/wm/usr/lib/x86_64-linux-gnu"
export XDG_DATA_DIRS="$stage/wm/usr/share:/usr/local/share:/usr/share" XDG_CONFIG_DIRS="$stage/wm/etc/xdg:/etc/xdg"
export C4_SETUP_UI=$(mktemp -d "$root/run.XXXXXX")
export PYTHONUSERBASE=$("$PYTHON" -m site --user-base)
export TMPDIR="$scratch" HOME="$scratch" XDG_RUNTIME_DIR="$scratch"
unset DISPLAY XAUTHORITY DBUS_SESSION_BUS_ADDRESS WAYLAND_DISPLAY
echo "Evidence: $C4_SETUP_UI"
timeout -k 8 180 unshare -Urn bash "$repo/$fixture/run_window_fixture.sh" "$scratch/run"
