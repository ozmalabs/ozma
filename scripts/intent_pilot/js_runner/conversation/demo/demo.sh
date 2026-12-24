#!/usr/bin/env bash
# Run the fixed-prompt chat demo in a private user/network namespace.
# Default entry is the official npm-loader.js (embedded Node 24.22.1 host);
# --direct-entry selects the index.js control.  No credentials, user input,
# tool approvals, arbitrary workdir or external Copilot binary are allowed.
set -euo pipefail

script_dir=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
python=${PYTHON:-python3}

usage() {
  cat <<'EOF'
Usage: demo.sh [--out DIR] [OPTIONS]
       demo.sh --host-only --host ABS --preload ABS --addon ABS --entry ABS [OPTIONS]

Runs the fixed prompt "Reply OK" once and checks the exact visible reply OK,
one unauthenticated loopback provider request, unchanged pinned package tree,
Node 24.22.1/libnode.so.137 mappings and no external Copilot/Node CLI process.

Selection mode (default with --out):
  --out DIR          Use a build layout produced by build.sh (requires the
                     ozma-chat-run selector unless --host-only is also given).
  --host-only        With --out, run the layout host directly without the
                     selector (useful for host-only builds).
  --direct-entry     Use pinned index.js instead of the default npm-loader.js.

Host-only explicit mode:
  --host-only --host ABS --preload ABS --addon ABS --entry ABS
                     Use explicit absolute paths to the Node 24 host, dispatch
                     preload.cjs, libozma_dispatch.so and pinned entry file.
                     Without --direct-entry, --entry must be npm-loader.js;
                     with --direct-entry it must be index.js.

Common options:
  --disable          Disable dispatch selection/preload (selector --disable).
  --low-memory       Opt in to selector --low-memory (or host --optimize-for-size
                     in host-only mode), independent of --disable.
  --report FILE      Write the JSON validation report to FILE.
  --online           With automatic temporary build only: permit online Cargo
                     dependency retrieval if offline fails.
  --help             Show this help.

Without --out or explicit --host-only paths, a new private temporary layout is
built with build.sh and removed on exit. The fixed invocation shape is:
  ozma-chat-run --host ABS --preload ABS --addon ABS --stats [--disable]
    [--low-memory] ABS_ENTRY -p "Reply OK" --disable-builtin-mcps
    --no-auto-update --model claude-sonnet-4.6
EOF
}

if (($#)) && [[ $1 == '--help' || $1 == '-h' ]]; then
  usage
  exit 0
fi

command -v "$python" >/dev/null || {
  echo "demo.sh: python3 is required" >&2
  exit 2
}

online=0
explicit_or_out=0
run_args=()
for arg in "$@"; do
  case "$arg" in
    --out|--out=*|--host-only|--host|--host=*|--preload|--preload=*|--addon|--addon=*|--entry|--entry=*)
      explicit_or_out=1
      run_args+=("$arg")
      ;;
    --online)
      online=1
      ;;
    *)
      run_args+=("$arg")
      ;;
  esac
done

if ((explicit_or_out)); then
  if ((online)); then
    echo "demo.sh: --online is only valid with automatic temporary build" >&2
    exit 2
  fi
  exec "$python" "$script_dir/demo.py" run "${run_args[@]}"
fi

umask 077
tmp=$(mktemp -d "${TMPDIR:-/tmp}/ozma-chat-demo-run.XXXXXX")
cleanup() {
  rm -rf -- "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

out="$tmp/out"
build_args=(--out "$out")
if ((online)); then
  build_args+=(--online)
fi
echo "Building chat demo into private temporary layout (removed on exit)..." >&2
"$script_dir/build.sh" "${build_args[@]}"
"$python" "$script_dir/demo.py" run --out "$out" "${run_args[@]}"
