#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Run the stock isolated INT-1 gate and retain its verdict independently
# of the strict media checks. Never reuse a caller-supplied state directory.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)
cd "$repo"
venv=${OZMA_GATE_PYTHON:-"$repo/../../ozma/.venv/bin/python"}
sdk=${OZMA_GATE_SDK:-"$repo/../../ozma-wt/sdk-b2/python/ozma-capability/src"}
ws=${OZMA_GATE_WEBSOCKETS:?Set OZMA_GATE_WEBSOCKETS to the trusted server websockets package directory}
client=${OZMA_GATE_WS_CLIENT:-/usr/lib/python3/dist-packages/websockets}
[[ -x "$venv" && -d "$sdk/ozma_capability" ]] || {
    echo 'Set OZMA_GATE_PYTHON and OZMA_GATE_SDK to the interpreter and SDK source.' >&2
    exit 2
}
git diff --quiet HEAD -- controller || { echo 'Replay archives HEAD; controller has local edits.' >&2; exit 2; }
cargo build --locked --offline -p ozma-controller -p ozma-controller-auth --bins
root=$(mktemp -d "${TMPDIR:-/tmp}/core-all-XXXXXXXX")
echo "Replay evidence: $root"
gate=$root/gate
git rev-parse HEAD HEAD:controller > "$root/source.txt"
# Concurrent builds can replace target/debug between target resets.
cp --reflink=auto target/debug/ozma-controller target/debug/ozma-controller-auth "$root/"
sha256sum "$root/ozma-controller" "$root/ozma-controller-auth" >> "$root/source.txt"
# target.sh resets PYTHONPATH, so both uvicorn and the client need the
# interpreter wrapper when websockets is supplied outside the project venv.
if [[ -d "$ws" && -d "$client" ]]; then
    mkdir "$root/shim" "$root/client"
    ln -s "$(realpath "$ws")" "$root/shim/websockets"
    ln -s "$(realpath "$client")" "$root/client/websockets"
    {
        echo '#!/usr/bin/env bash'
        # core_replay.py expects InvalidStatusCode on a rejected handshake;
        # uvicorn requires the newer server API. Keep package paths separate.
        printf 'shim=%q\n' "$root/shim"
        printf 'case ${1:-} in */core_replay.py|*/judge.py) shim=%q ;; esac\n' "$root/client"
        echo 'export PYTHONPATH="$shim${PYTHONPATH:+:$PYTHONPATH}"'
        printf 'exec %q "$@"\n' "$venv"
    } > "$root/python"
    chmod 700 "$root/python"
    python=$root/python
else
    echo 'Set OZMA_GATE_WEBSOCKETS and OZMA_GATE_WS_CLIENT to the server and client package directories.' >&2
    exit 2
fi
clean=(env -i PATH="$PATH" HOME="$root" TMPDIR="$root" LANG=C.UTF-8 PYTHONDONTWRITEBYTECODE=1)
"${clean[@]}" "$python" -c 'import sys, websockets; print(sys.version, websockets.__version__)' >> "$root/source.txt"
"${clean[@]}" PYTHONPATH="$root/client" "$venv" -c 'import websockets; print(websockets.__version__)' >> "$root/source.txt"
status=0
"${clean[@]}" OZMA_GATE_PYTHON="$python" OZMA_GATE_SDK="$sdk" \
    OZMA_GATE_EDGE="$root/ozma-controller" OZMA_GATE_TOOL="$root/ozma-controller-auth" \
    OZMA_GATE_C0_REPO="$repo" "$here/run_replay.sh" "$gate" > "$root/run.log" 2>&1 || status=$?
echo "INT-1 exit: $status (see $root/run.log and $gate/report.md)"
"${clean[@]}" "$python" - "$gate" <<'PY' || status=1
import json, pathlib, sys
direct = pathlib.Path(sys.argv[1]) / 'direct'
comparison = json.loads((direct / 'comparison.json').read_text())
if len(comparison) != 16 or any(comparison.values()):
    sys.exit('Incomplete or divergent Python replay; see direct/comparison.json')
for baseline in sorted(pathlib.Path('docs/controller-migration/core-replay/baseline').glob('[0-9][0-9]-*.json')):
    record = direct / baseline.name
    if record.read_bytes() != baseline.read_bytes():
        print('Raw Python record differs:', baseline.name, '(inspect transport details)')
print('Direct Python: 16 scenarios, zero C0 comparison differences')
PY
"${clean[@]}" "$python" "$here/check_proxy_differences.py" --all-c0 --gate "$gate" 2>&1 | tee "$root/proxy.log" || status=1
exit "$status"
