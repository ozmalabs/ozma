#!/usr/bin/env bash
# Sandboxed preview of the original Copilot entry through ozma-run.
# Only --version, --help and controlled-PTY no-args interactive are allowed.
# No credentials are read, no account input is accepted, and every CLI run is
# placed behind the fail-closed no-network sandbox.
set -euo pipefail

script_dir=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
python=${PYTHON:-python3}

usage() {
  cat <<'EOF'
Usage: demo.sh [MODE] [--disable] [--stats|--no-stats] [--out DIR] [--online] [--usage]

Modes (exactly one; default with no mode is interactive):
  --version       Run ENTRY --version
  --help          Run ENTRY --help
  --interactive   Run ENTRY with no arguments in a controlled PTY; resize it
                  automatically, then exit with two Ctrl+C interrupts. No
                  account input is accepted. Fails if a PTY cannot be created.

Options:
  --disable       Pass --disable to ozma-run before ENTRY.
  --low-memory    Opt in to selector --low-memory (passed to ozma-run before
                  ENTRY, independent of --disable).
  --stats         Pass --stats to ozma-run (default).
  --no-stats      Omit --stats.
  --out DIR       Use an existing build layout from build.sh instead of
                  building into disposable temporary storage.
  --online        Explicitly allow online Cargo dependency retrieval when
                  building (still tries --offline first).
  --usage         Show this help for the preview script itself.

No other modes or arbitrary entry arguments are accepted.
EOF
}

mode=""
mode_set=0
disable=0
low_memory=0
stats=1
out=""
online=0

while (($#)); do
  case "$1" in
    --version)
      [[ $mode_set -eq 0 ]] || { echo "demo.sh: choose only one mode" >&2; exit 2; }
      mode=version
      mode_set=1
      shift
      ;;
    --help)
      [[ $mode_set -eq 0 ]] || { echo "demo.sh: choose only one mode" >&2; exit 2; }
      mode=help
      mode_set=1
      shift
      ;;
    --interactive)
      [[ $mode_set -eq 0 ]] || { echo "demo.sh: choose only one mode" >&2; exit 2; }
      mode=interactive
      mode_set=1
      shift
      ;;
    --disable)
      disable=1
      shift
      ;;
    --low-memory)
      low_memory=1
      shift
      ;;
    --stats)
      stats=1
      shift
      ;;
    --no-stats)
      stats=0
      shift
      ;;
    --out)
      (($# >= 2)) || { echo "demo.sh: --out requires a directory" >&2; exit 2; }
      out=$2
      shift 2
      ;;
    --out=*)
      out=${1#*=}
      shift
      ;;
    --online)
      online=1
      shift
      ;;
    --usage)
      usage
      exit 0
      ;;
    *)
      echo "demo.sh: unsupported argument/mode: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ $mode_set -eq 0 ]]; then
  mode=interactive
fi

[[ $(uname -sm) == 'Linux x86_64' ]] || { echo "demo.sh: Linux x86-64 is required" >&2; exit 2; }
command -v "$python" >/dev/null || { echo "demo.sh: python3 is required" >&2; exit 2; }

umask 077
tmp=$(mktemp -d "${TMPDIR:-/tmp}/ozma-js-preview-demo.XXXXXX")
cleanup() {
  rm -rf -- "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

if [[ -z "$out" ]]; then
  out="$tmp/out"
  build_args=(--out "$out")
  if ((online)); then
    build_args+=(--online)
  fi
  echo "Building preview in private temporary storage (all temporary state is removed on exit)..." >&2
  bash "$script_dir/build.sh" "${build_args[@]}"
else
  [[ -d "$out" ]] || { echo "demo.sh: build output directory not found: $out" >&2; exit 1; }
  out=$(CDPATH= cd -- "$out" && pwd -P)
fi

mkdir -m 700 -- "$tmp/home" "$tmp/work" "$tmp/tmpdir"

run_args=(
  run
  --out "$out"
  --mode "$mode"
  --home "$tmp/home"
  --work "$tmp/work"
  --tmpdir "$tmp/tmpdir"
)
if ((disable)); then
  run_args+=(--disable)
fi
if ((low_memory)); then
  run_args+=(--low-memory)
fi
if ((!stats)); then
  run_args+=(--no-stats)
fi

"$python" "$script_dir/preview.py" "${run_args[@]}"
