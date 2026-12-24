#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Independent C3 recorder check and INT-1 HTTP measurement. No gate overrides.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
cd "$here/../../.."
py=${OZMA_GATE_PYTHON:?Set OZMA_GATE_PYTHON}
sdk=${OZMA_GATE_SDK:?Set OZMA_GATE_SDK}
ws=${OZMA_GATE_WEBSOCKETS:?Set OZMA_GATE_WEBSOCKETS to the websockets package directory}
[[ -x $py && -d $sdk/ozma_capability && -f $ws/__init__.py ]] || exit 2
export CARGO_BUILD_JOBS=2
timeout 300 cargo build --offline --locked -p ozma-controller-core --bin ozma-core-nodes-testserver \
    -p ozma-controller --bin ozma-controller -p ozma-controller-auth --bin ozma-controller-auth
umask 077
root=$(mktemp -d "${TMPDIR:-/tmp}/focus-XXXXXXXX")
echo "Private evidence: $root"
core=ozma-controller-core/replay
scenario=c3-01-focus-routing.json
mkdir "$root/scenarios" "$root/shim"
cp "$core/scenarios/$scenario" "$root/scenarios/"
cp --reflink=auto target/debug/{ozma-core-nodes-testserver,ozma-controller,ozma-controller-auth} "$root/"
ln -s "$(realpath "$ws")" "$root/shim/websockets"
{
    echo '#!/usr/bin/env bash'
    printf 'export PYTHONPATH=%q${PYTHONPATH:+:$PYTHONPATH}\n' "$root/shim"
    printf 'exec %q "$@"\n' "$py"
} > "$root/python"
chmod 700 "$root/python"
clean=(env -i PATH="$PATH" HOME="$root" TMPDIR="$root" LANG=C.UTF-8 PYTHONDONTWRITEBYTECODE=1)
{
    git rev-parse HEAD HEAD:controller
    git status --short -- controller ozma-controller{,-auth,-core} ozma-capability Cargo.lock
    sha256sum "$root"/ozma-* "$root/scenarios/$scenario" tools/controller_migration/core_replay.py \
        docs/controller-migration/core-replay/scenarios/_node_wire.json "$here/run_focus_latency.sh"
    "${clean[@]}" "$root/python" -c 'import sys, websockets; print(sys.version, websockets.__version__)'
} > "$root/source.txt"

# Only the test server implements the internal recorder operation. The PID
# namespace also tears down its background process on failure or timeout.
timeout -k 5 120 "${clean[@]}" OZMA_C2_REPLAY_ROOT="$root/state" \
    OZMA_C2_TESTSERVER="$root/ozma-core-nodes-testserver" \
    bwrap --ro-bind / / --dev /dev --tmpfs /run --tmpfs /var/lib --bind "$root" "$root" \
    --unshare-net --unshare-pid --die-with-parent --proc /proc \
    "$root/python" "$here/judge.py" extra --harness tools/controller_migration/core_replay.py \
    --target-config "$core/target.json" --scenarios "$root/scenarios" --out "$root/result"
# `extra` reports failed expectations but exits zero. Require the entire record.
"${clean[@]}" "$py" - "$root" "$scenario" <<'PY'
import json, pathlib, sys
root, name = pathlib.Path(sys.argv[1]), sys.argv[2]
expected = json.loads((root / 'scenarios' / name).read_text())['steps']
actual = json.loads((root / 'result' / name).read_text())['steps']
if len(expected) != 27 or len(actual) != 27:
    sys.exit('Incomplete C3 scenario')
for i, (step, result) in enumerate(zip(expected, actual), 1):
    if result['index'] != i or result['name'] != step['name'] or (
        'expect' in step and result.get('expect_ok') is not True
    ):
        sys.exit(f'C3 step {i} failed: {step["name"]}')
last = actual[-1]
if last['request'] != {'op': 'focus_latency'} or last['expect'] != {'count': 1, 'window': 1}:
    sys.exit('Unexpected recorder contract')
print('C3 test server PASS:', last['response'])
PY

# The stock runner creates its own isolated network and PID namespaces.
timeout -k 5 120 "${clean[@]}" OZMA_GATE_PYTHON="$root/python" OZMA_GATE_SDK="$sdk" \
    OZMA_GATE_EDGE="$root/ozma-controller" OZMA_GATE_TOOL="$root/ozma-controller-auth" \
    OZMA_GATE_C0_REPO="$PWD" "$here/run_focus_latency.sh" "$root/http" 500
git rev-parse HEAD HEAD:controller | diff - <(head -2 "$root/source.txt")
"${clean[@]}" "$py" - "$root/http/focus-latency.json" <<'PY'
import json, pathlib, sys
data = json.loads(pathlib.Path(sys.argv[1]).read_text())
if data['switches'] != 500 or data['status_showing_old_focus'] != 0:
    sys.exit('Incomplete HTTP run or stale focus')
print('Integrated HTTP: 500 switches, zero stale status reads')
PY
