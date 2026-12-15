#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# C4 gate: build, lint and test the touched crates, then the Python <-> Rust
# compatibility checks (compat.py) with each interpreter given.
#
#   ozma-controller-keystore/gate/run_gate.sh [PYTHON...]
#
# PYTHON defaults to /usr/bin/python3. Give a second interpreter with the
# `mnemonic` package to check BIP39 words (without it key_store.py uses its
# hex fallback). compat.py writes only under a fresh temporary directory,
# never binds a port and never reads the running controller's state.
# compat_mesh_ca.py (C4.1) checks the X.509 mesh CA against mesh_ca.py the
# same way.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
CRATES=(-p ozma-controller-keystore -p ozma-controller-auth -p ozma-controller -p ozma-capability -p ozma-capability-workload)
cd "$REPO"
cargo build "${CRATES[@]}"
cargo clippy "${CRATES[@]}" --all-targets -- -D warnings
cargo test -p ozma-controller-keystore -p ozma-controller-auth -p ozma-capability -p ozma-capability-workload
cargo build --release -p ozma-controller-keystore -p ozma-controller-auth -p ozma-controller
status=0
for py in "${@:-/usr/bin/python3}"; do
    echo "== compat.py with $py"
    "$py" "$HERE/compat.py" "$REPO/controller" "$REPO/target/release/ozma-keystore" "$REPO/target/release/ozma-controller-auth" 2>/dev/null || status=1
    echo "== compat_mesh_ca.py (C4.1 X.509 mesh CA) with $py"
    "$py" "$HERE/compat_mesh_ca.py" "$REPO/controller" "$REPO/target/release/ozma-keystore" 2>/dev/null || status=1
done
exit $status
