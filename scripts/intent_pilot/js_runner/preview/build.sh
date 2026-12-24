#!/usr/bin/env bash
# Build the host, selection runner and dispatch addon into one preview layout.
# Downloads the pinned npm modules through verified tarballs, uses offline Cargo
# builds by default, and places all temporary state under a private temp dir.
set -euo pipefail

script_dir=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
root=$(CDPATH= cd -- "$script_dir/.." && pwd -P)
python=${PYTHON:-python3}
lockfile="$script_dir/package-lock.json"

usage() {
  cat <<'EOF'
Usage: build.sh [--out DIR] [--online]

Builds host (ozma-js), selection (ozma-run) and dispatch
(libozma_dispatch.so + dispatch/preload.cjs) into DIR with pinned verified npm
modules under DIR/node_modules. Default DIR: preview/out.

Cargo builds always use --locked and separate --target-dir directories under a
private temporary directory. Offline builds are attempted first. If dependencies
are absent, the build fails unless --online is passed explicitly.
EOF
}

out=""
online=0
while (($#)); do
  case "$1" in
    --out)
      (($# >= 2)) || { echo "build.sh: --out requires a directory" >&2; exit 2; }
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
    --help|-h)
      usage
      exit 0
      ;;
    *)
      echo "build.sh: unsupported argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

[[ $(uname -sm) == 'Linux x86_64' ]] || { echo "build.sh: Linux x86-64 is required" >&2; exit 2; }
command -v "$python" >/dev/null || { echo "build.sh: python3 is required" >&2; exit 2; }
command -v cargo >/dev/null || { echo "build.sh: cargo is required" >&2; exit 2; }

[[ -f "$lockfile" ]] || {
  echo "build.sh: shipped pinned lockfile missing: $lockfile" >&2
  exit 1
}
[[ -n "$out" ]] || out="$script_dir/out"

for component in host selection dispatch; do
  [[ -f "$root/$component/Cargo.toml" ]] || {
    echo "build.sh: missing sibling crate $component/Cargo.toml under $root" >&2
    exit 1
  }
done

preload=""
for candidate in \
  "$root/dispatch/preload.cjs" \
  "$root/dispatch/src/preload.cjs" \
  "$root/dispatch/preload/preload.cjs"; do
  if [[ -f "$candidate" ]]; then
    preload=$candidate
    break
  fi
done
[[ -n "$preload" ]] || {
  echo "build.sh: dispatch preload.cjs not found (expected dispatch/preload.cjs)" >&2
  exit 1
}

# Output directory must be new/empty or marker-owned by a prior preview build.
# Never overwrite, replace or delete unrelated files, node_modules, or any
# pre-existing staging/backup paths, and refuse symlinked output paths.
"$python" "$script_dir/preview.py" prepare-build-out --out "$out" >/dev/null
[[ -d "$out" && ! -L "$out" ]] || {
  echo "build.sh: refusing unsafe output directory: $out" >&2
  exit 1
}
out=$(CDPATH= cd -- "$out" && pwd -P)

umask 077
tmp=$(mktemp -d "${TMPDIR:-/tmp}/ozma-js-preview-build.XXXXXX")
cleanup() {
  rm -rf -- "$tmp"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

mkdir -m 700 -- "$tmp/home" "$tmp/work" "$tmp/cache" "$tmp/logs" "$tmp/targets"

echo "Retrieving and verifying pinned npm modules (SRI from $lockfile)..." >&2
"$python" "$script_dir/preview.py" fetch-modules \
  --dest "$out" \
  --lockfile "$lockfile" \
  --workdir "$tmp/work" \
  --home "$tmp/home" \
  --cache "$tmp/cache" >/dev/null

libnode="$out/node_modules/@kungfu-tech/libnode-linux-x64/dist/node/libnode.so.127"
node_include="$out/node_modules/@kungfu-tech/libnode-linux-x64/dist/node/include"
[[ -f "$libnode" && -f "$node_include/node.h" ]] || {
  echo "build.sh: verified libnode installation is incomplete" >&2
  exit 1
}

orig_path=${PATH:-/usr/bin:/bin}
orig_home=${HOME:-}
cargo_home=${CARGO_HOME:-}
if [[ -z "$cargo_home" && -n "$orig_home" && -d "$orig_home/.cargo" ]]; then
  cargo_home="$orig_home/.cargo"
fi
rustup_home=${RUSTUP_HOME:-}
if [[ -z "$rustup_home" && -n "$orig_home" && -d "$orig_home/.rustup" ]]; then
  rustup_home="$orig_home/.rustup"
fi

build_env=(
  "PATH=$orig_path"
  "HOME=$tmp/home"
  "TMPDIR=$tmp"
  "LANG=C.UTF-8"
  "OZMA_LIBNODE=$libnode"
  "OZMA_NODE_INCLUDE=$node_include"
)
if [[ -n "$cargo_home" ]]; then
  build_env+=("CARGO_HOME=$cargo_home")
fi
if [[ -n "$rustup_home" ]]; then
  build_env+=("RUSTUP_HOME=$rustup_home")
fi
for name in CC CXX AR; do
  if [[ -n "${!name:-}" ]]; then
    build_env+=("$name=${!name}")
  fi
done

build_one() {
  local label=$1
  local manifest=$2
  local target="$tmp/targets/$label"
  local log="$tmp/logs/cargo-$label.log"
  local -a args=(
    build
    --manifest-path "$manifest"
    --locked
    --release
    --target-dir "$target"
  )
  if env -i "${build_env[@]}" CARGO_NET_OFFLINE=true cargo "${args[@]}" --offline >"$log" 2>&1; then
    echo "Built $label (offline, --locked)" >&2
    return 0
  fi
  if ((online)); then
    echo "Offline Cargo build for $label failed; retrying with online dependency access because --online was explicit." >&2
    cat "$log" >&2
    env -i "${build_env[@]}" cargo "${args[@]}"
  else
    cat "$log" >&2
    echo "build.sh: offline Cargo build for $label failed. Missing dependencies? Re-run with --online to permit network access explicitly." >&2
    return 1
  fi
}

build_one host "$root/host/Cargo.toml"
build_one selection "$root/selection/Cargo.toml"
build_one dispatch "$root/dispatch/Cargo.toml"

host_bin="$tmp/targets/host/release/ozma-js"
runner_bin="$tmp/targets/selection/release/ozma-run"
addon_lib="$tmp/targets/dispatch/release/libozma_dispatch.so"
for artifact in "$host_bin" "$runner_bin" "$addon_lib"; do
  [[ -f "$artifact" ]] || {
    echo "build.sh: expected artifact was not produced: $artifact" >&2
    exit 1
  }
done

# Re-validate before writing artifacts so markers, node_modules or owned files
# cannot have become symlinks or unexpected entries during the build.
"$python" "$script_dir/preview.py" prepare-build-out --out "$out" >/dev/null
[[ -d "$out" && ! -L "$out" ]] || {
  echo "build.sh: refusing unsafe output directory before install: $out" >&2
  exit 1
}
for target in "$out/ozma-js" "$out/ozma-run" "$out/libozma_dispatch.so" "$out/dispatch" "$out/dispatch/preload.cjs"; do
  if [[ -L "$target" ]]; then
    echo "build.sh: refusing symlink artifact target: $target" >&2
    exit 1
  fi
done

install -m 0755 -- "$host_bin" "$out/ozma-js"
install -m 0755 -- "$runner_bin" "$out/ozma-run"
install -m 0755 -- "$addon_lib" "$out/libozma_dispatch.so"
install -D -m 0644 -- "$preload" "$out/dispatch/preload.cjs"

"$python" "$script_dir/preview.py" verify-build --out "$out" >/dev/null
echo "Preview build ready in $out" >&2
