#!/usr/bin/env bash
# Build the self-contained chat demo layout into a new/empty output directory.
# Fetches the pinned @github/copilot@1.0.63 package from the shipped registry
# lockfile, builds the host via sibling engine24/portable.sh (Node 24.22.1) and
# builds dispatch plus the conversation profile selector in private external
# Cargo target directories.
set -euo pipefail

script_dir=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
python=${PYTHON:-python3}

usage() {
  cat <<'EOF'
Usage: build.sh [--out DIR] [--host-only] [--online]

Builds the chat demo layout from the existing sibling sources:
  - pinned @github/copilot@1.0.63 (registry lockfile, exact SRI, --omit=optional,
    --ignore-scripts, optional native packages refused)
  - host via ../engine24/portable.sh (Node 24.22.1 / libnode.so.137)
  - dispatch preload/addon and conversation/profile ozma-chat-run selector
    (unless --host-only; host-only omits the selector build)

DIR must be a new or empty non-symlink directory; non-empty, file or symlink
outputs are refused without modification. Without --out, a fresh private
directory is created and its absolute path is printed on stdout. The default
Cargo build is --locked --offline in external temporary target directories;
--online explicitly permits dependency retrieval if the offline build fails.
EOF
}

case "${1:-}" in
  --help|-h)
    usage
    exit 0
    ;;
esac

command -v "$python" >/dev/null || {
  echo "build.sh: python3 is required" >&2
  exit 2
}
exec "$python" "$script_dir/demo.py" build "$@"
