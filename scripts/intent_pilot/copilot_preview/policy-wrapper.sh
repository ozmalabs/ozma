#!/bin/sh
# Experiment-only wrapper for terminal.py, which replaces the child environment.
# It opts in to the disposable allocator policy and execs the Rust pass-through
# launcher, which in turn execs the pinned unmodified Copilot executable.
set -eu
here=${0%/*}
COPILOT_PREVIEW_ALLOCATOR_POLICY=disposable \
  exec "$here/launcher/target/release/copilot-preview" "$@"
