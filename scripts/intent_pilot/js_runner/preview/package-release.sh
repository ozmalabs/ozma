#!/usr/bin/env bash
# Build a deterministic, source-only release tarball from an explicit allowlist
# of original source (host, selection, dispatch, preview) plus project license.
# No npm modules, build results, vendor binaries, targets, or Copilot code are
# packaged. Archive member paths are verified to be relative and safe.
set -euo pipefail

script_dir=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
js_runner=$(CDPATH= cd -- "$script_dir/.." && pwd -P)
python=${PYTHON:-python3}

usage() {
  cat <<'EOF'
Usage: package-release.sh [--out FILE]

Creates a source-only release tarball containing allowlisted original source
from host/, selection/, dispatch/ and preview/ plus the project COPYING and
LICENSE.txt at the archive root. Includes selection JSON sources needed by
include_str! but excludes node_modules, results, vendor binaries, target
directories, patch/copy artifacts and copied Copilot code. The shipped
preview/package-lock.json is included. All archive paths are relative and
verified after writing.

Default output: ./ozma-js-preview-source.tar.gz
EOF
}

out=""
while (($#)); do
  case "$1" in
    --out|-o)
      (($# >= 2)) || { echo "package-release.sh: --out requires a file" >&2; exit 2; }
      out=$2
      shift 2
      ;;
    --out=*)
      out=${1#*=}
      shift
      ;;
    --help|-h)
      usage
      exit 0
      ;;
    *)
      echo "package-release.sh: unsupported argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

[[ $(uname -sm) == 'Linux x86_64' ]] || { echo "package-release.sh: Linux x86-64 is required" >&2; exit 2; }
command -v "$python" >/dev/null || { echo "package-release.sh: python3 is required" >&2; exit 2; }

if [[ -z "$out" ]]; then
  out="$PWD/ozma-js-preview-source.tar.gz"
fi

"$python" "$script_dir/preview.py" package \
  --out "$out" \
  --js-runner-root "$js_runner"
