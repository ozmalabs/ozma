#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# C5 gate: state import and export (ozma-controller state import|export).
#
#   ozma-controller/gate/c5/run_gate.sh [PYTHON]
#
# 1. clippy and the C5 tests (tests/c5_state.rs: round trip, the core's
#    setup on the imported state, idempotence and --force, fail-closed
#    inputs, a kill at every step, modes, no secret printed);
# 2. the release binary, then c5_gate.py in a user and network namespace
#    (unshare -rn: loopback only, nothing reaches a running controller, no
#    port is bound): fixtures written by the Python controller's own
#    modules and the final state of every C0 scenario, each through
#    import → export → import → export, with the Python loaders run on the
#    export.
#
# PYTHON (default /usr/bin/python3) needs the controller's requirements
# (PyNaCl, cryptography, argon2-cffi, FastAPI for the C0 harness).
# C0 harness and scenarios: OZMA_GATE_C0_REPO (default: the main checkout),
# read only. Output: GATE_DIR (default /tmp/c5-gates/run), report.md there.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
PY="${1:-/usr/bin/python3}"
C0="${OZMA_GATE_C0_REPO:-/applications/data/projects/ozma}"
GATE_DIR="${GATE_DIR:-/tmp/c5-gates/run}"
cd "$REPO"
cargo clippy -p ozma-controller --all-targets -- -D warnings
cargo test -p ozma-controller --lib state_migration
cargo test -p ozma-controller --test c5_state
cargo build --release -p ozma-controller
exec unshare -rn env -u OZMA_CONTROLLER_MASTER_KEY_FILE -u OZMA_CONTROLLER_KEY_PASSPHRASE_FILE \
    "$PY" "$HERE/c5_gate.py" "$REPO/target/release/ozma-controller" "$REPO/controller" "$C0" "$GATE_DIR"
