#!/usr/bin/env bash
# Portable, self-contained build of the existing ../../host ozma-js binary
# against the pinned Node 24 libnode package and official Node v24.22.1 headers.
#
# Output (ABS_NEW_BUILD_DIR must be a new absolute path or an empty directory):
#   ABS_NEW_BUILD_DIR/ozma-js
#   ABS_NEW_BUILD_DIR/libnode24/libnode.so.137 (+ license/manifest files)
#
# All downloads, headers, Cargo target output and HOME live in a private mktemp
# directory under TMPDIR and are removed on exit. Existing output paths are
# never modified or deleted. Standalone: uses only TMPDIR and ABS_NEW_BUILD_DIR.
set -euo pipefail

script_dir=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
host_dir=$(CDPATH= cd -- "$script_dir/../../host" 2>/dev/null && pwd -P) || {
  echo "portable.sh: expected existing host sources at $script_dir/../../host" >&2
  exit 1
}

# Verified pins (see README.md and results/verification.json):
PKG_URL='https://registry.npmjs.org/@scriptc/libnode-linux-x64-gnu/-/libnode-linux-x64-gnu-0.6.0.tgz'
PKG_SRI='sha512-uXMoQ1c5qd5VRU+x77Dry6E822/efwG7FONR7F7IUycjB2Th2VpmedeVVPcM3puHUcTBCnSm9dVuw52omC2AJw=='
PKG_SHA1='454fe1510693dbf1470dde6ab431b5f582fe87d2'
LIBNODE_SHA256='60cdfb2098094ea576bcf87f2e9afe0245b06f4f64ef7b46c8bc43eb6ffc67f6'
HEADERS_URL='https://nodejs.org/dist/v24.22.1/node-v24.22.1-headers.tar.gz'
HEADERS_SHA256='322e0a27db9088093ab8347bdc8c7e0aaa21dc9ed548390bf06b394494c09267'
NODE_VERSION='24.22.1'
NODE_MODULE_VERSION='137'

usage() {
  cat <<'EOF'
Usage: portable.sh ABS_NEW_BUILD_DIR

Builds the existing ../../host ozma-js host against the pinned
@scriptc/libnode-linux-x64-gnu 0.6.0 (libnode.so.137, Node v24.22.1, ABI 137)
and official Node v24.22.1 headers into ABS_NEW_BUILD_DIR:

  ABS_NEW_BUILD_DIR/ozma-js
  ABS_NEW_BUILD_DIR/libnode24/

ABS_NEW_BUILD_DIR must be an absolute path that does not exist yet or is an
empty non-symlink directory. Existing non-empty directories, files and
symlinks are refused without modification or deletion. Temporary downloads,
headers, Cargo output and a private HOME use mktemp under TMPDIR and are
removed on exit; ABS_NEW_BUILD_DIR is never deleted. Requires Linux x86-64,
bash, curl, tar, python3, g++/ar and Rust/Cargo (rustup homes are preserved).
EOF
}

if (($# == 1)) && [[ $1 == '-h' || $1 == '--help' ]]; then
  usage
  exit 0
fi
if (($# != 1)); then
  echo "portable.sh: exactly one argument ABS_NEW_BUILD_DIR is required" >&2
  usage >&2
  exit 2
fi

out_arg=$1
[[ -n "$out_arg" ]] || {
  echo "portable.sh: ABS_NEW_BUILD_DIR is empty" >&2
  exit 2
}
[[ "$out_arg" == /* ]] || {
  echo "portable.sh: ABS_NEW_BUILD_DIR must be an absolute path: $out_arg" >&2
  exit 2
}
out=$out_arg
while [[ "$out" == */ && "$out" != "/" ]]; do
  out=${out%/}
done
[[ "$out" != "/" ]] || {
  echo "portable.sh: refusing root as output directory" >&2
  exit 2
}
out_base=$(basename -- "$out")
[[ "$out_base" != '.' && "$out_base" != '..' && -n "$out_base" ]] || {
  echo "portable.sh: invalid output directory name: $out_arg" >&2
  exit 2
}
out_parent=$(dirname -- "$out")
[[ -d "$out_parent" ]] || {
  echo "portable.sh: output parent directory does not exist: $out_parent" >&2
  exit 2
}
out_parent_real=$(CDPATH= cd -- "$out_parent" && pwd -P)
out="$out_parent_real/$out_base"

if [[ -L "$out" ]]; then
  echo "portable.sh: refusing symlink output path: $out_arg" >&2
  exit 2
fi
if [[ -e "$out" ]]; then
  if [[ ! -d "$out" ]]; then
    echo "portable.sh: refusing existing non-directory output path: $out_arg" >&2
    exit 2
  fi
  if [[ -n "$(find "$out" -mindepth 1 -maxdepth 1 -print -quit)" ]]; then
    echo "portable.sh: refusing non-empty existing output directory: $out_arg" >&2
    exit 2
  fi
fi

[[ $(uname -sm) == 'Linux x86_64' ]] || {
  echo "portable.sh: Linux x86-64 is required" >&2
  exit 2
}
for tool in curl tar python3 g++ ar cargo; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "portable.sh: required tool not found: $tool" >&2
    exit 2
  }
done
for required in Cargo.toml Cargo.lock build.rs csrc/bridge.cc src/main.rs; do
  [[ -f "$host_dir/$required" ]] || {
    echo "portable.sh: missing host source file: $host_dir/$required" >&2
    exit 1
  }
done

# Create only a new/empty output directory; mkdir fails atomically on a race.
if [[ ! -e "$out" ]]; then
  mkdir -m 0755 -- "$out" || {
    echo "portable.sh: could not create new output directory: $out" >&2
    exit 1
  }
fi
out=$(CDPATH= cd -- "$out" && pwd -P)

umask 077
tmp=''
cleanup() {
  # Only ever remove the private mktemp directory created by this invocation.
  case "${tmp:-}" in
    */ozma-engine24-portable.??????)
      if [[ -d "$tmp" && ! -L "$tmp" ]]; then
        rm -rf -- "$tmp"
      fi
      ;;
  esac
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

tmp=$(mktemp -d "${TMPDIR:-/tmp}/ozma-engine24-portable.XXXXXX")
mkdir -m 700 -- "$tmp/home" "$tmp/work" "$tmp/downloads" "$tmp/extract" "$tmp/headers"

pkg_tgz="$tmp/downloads/libnode-linux-x64-gnu-0.6.0.tgz"
headers_tgz="$tmp/downloads/node-v24.22.1-headers.tar.gz"

echo "Downloading pinned libnode 0.6.0 and Node v24.22.1 headers..." >&2
curl -fsSL --proto '=https' --retry 2 --connect-timeout 30 -o "$pkg_tgz" "$PKG_URL"
curl -fsSL --proto '=https' --retry 2 --connect-timeout 30 -o "$headers_tgz" "$HEADERS_URL"

python3 - "$pkg_tgz" "$headers_tgz" "$PKG_SRI" "$PKG_SHA1" "$HEADERS_SHA256" <<'PY'
import base64
import hashlib
import sys

pkg = open(sys.argv[1], "rb").read()
sri = "sha512-" + base64.b64encode(hashlib.sha512(pkg).digest()).decode()
sha1 = hashlib.sha1(pkg).hexdigest()
if sri != sys.argv[3]:
    raise SystemExit(f"libnode tarball SHA-512 SRI mismatch: {sri}")
if sha1 != sys.argv[4]:
    raise SystemExit(f"libnode tarball SHA-1 mismatch: {sha1}")
headers = open(sys.argv[2], "rb").read()
sha256 = hashlib.sha256(headers).hexdigest()
if sha256 != sys.argv[5]:
    raise SystemExit(f"headers SHA-256 mismatch: {sha256}")
PY

tar -xzf "$pkg_tgz" -C "$tmp/extract"
tar -xzf "$headers_tgz" -C "$tmp/headers"

python3 - "$tmp/extract/package" "$tmp/headers/node-v24.22.1/include/node/node_version.h" "$NODE_VERSION" "$NODE_MODULE_VERSION" "$LIBNODE_SHA256" <<'PY'
import hashlib
import json
import re
import sys
from pathlib import Path

pkg = Path(sys.argv[1])
manifest = json.loads((pkg / "manifest.json").read_text())
if manifest.get("nodeVersion") != sys.argv[3] or manifest.get("moduleVersion") != int(sys.argv[4]):
    raise SystemExit("unexpected libnode manifest version or ABI")
if manifest["files"]["libnode.so.137"]["sha256"] != sys.argv[5]:
    raise SystemExit("pinned libnode.so.137 SHA-256 mismatch in manifest")
for name, meta in manifest["files"].items():
    data = (pkg / name).read_bytes()
    if len(data) != meta["size"] or hashlib.sha256(data).hexdigest() != meta["sha256"]:
        raise SystemExit(f"libnode manifest file mismatch: {name}")
text = Path(sys.argv[2]).read_text()
values = {
    m.group(1): int(m.group(2))
    for m in re.finditer(
        r"^#define\s+(NODE_MAJOR_VERSION|NODE_MINOR_VERSION|NODE_PATCH_VERSION|NODE_MODULE_VERSION)\s+(\d+)\s*$",
        text,
        re.MULTILINE,
    )
}
version = f"{values.get('NODE_MAJOR_VERSION')}.{values.get('NODE_MINOR_VERSION')}.{values.get('NODE_PATCH_VERSION')}"
if version != sys.argv[3] or values.get("NODE_MODULE_VERSION") != int(sys.argv[4]):
    raise SystemExit(f"unexpected headers version/ABI: {version}/{values.get('NODE_MODULE_VERSION')}")
PY

libnode_out="$out/libnode24"
mkdir -m 0755 -- "$libnode_out"
install -m 0755 -- "$tmp/extract/package/libnode.so.137" "$libnode_out/libnode.so.137"
for extra in LICENSE SCRIPTC_LICENSE THIRD_PARTY_NOTICES manifest.json package.json; do
  install -m 0644 -- "$tmp/extract/package/$extra" "$libnode_out/$extra"
done

# Node 24 headers require C++20 while the unmodified host build.rs passes
# -std=c++17; append -std=c++20 last via CXX without editing host sources.
cxx_wrapper="$tmp/cxx-cxx20.sh"
cat > "$cxx_wrapper" <<'EOF'
#!/bin/sh
exec g++ "$@" -std=c++20
EOF
chmod 700 -- "$cxx_wrapper"

# Preserve the caller's Rust/rustup toolchain even though child HOME is private.
orig_path=${PATH:-/usr/bin:/bin}
orig_home=${HOME:-}
cargo_bin=$(command -v cargo)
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
  "CARGO_NET_OFFLINE=true"
  "OZMA_LIBNODE=$libnode_out/libnode.so.137"
  "OZMA_NODE_INCLUDE=$tmp/headers/node-v24.22.1/include/node"
  "CXX=$cxx_wrapper"
)
if [[ -n "$cargo_home" ]]; then
  build_env+=("CARGO_HOME=$cargo_home")
fi
if [[ -n "$rustup_home" ]]; then
  build_env+=("RUSTUP_HOME=$rustup_home")
fi
for name in CARGO RUSTUP_TOOLCHAIN RUSTC RUSTDOC AR; do
  if [[ -n "${!name:-}" ]]; then
    build_env+=("$name=${!name}")
  fi
done

echo "Building unmodified host in a private Cargo target directory..." >&2
cargo_log="$tmp/cargo.log"
if ! env -i "${build_env[@]}" "$cargo_bin" build \
  --manifest-path "$host_dir/Cargo.toml" \
  --locked --release --offline --target-dir "$tmp/target" >"$cargo_log" 2>&1; then
  cat "$cargo_log" >&2
  echo "portable.sh: offline Cargo build failed (--locked)" >&2
  exit 1
fi

host_bin="$tmp/target/release/ozma-js"
[[ -x "$host_bin" ]] || {
  echo "portable.sh: expected host binary was not produced: $host_bin" >&2
  exit 1
}

if [[ -e "$out/ozma-js" || -L "$out/ozma-js" ]]; then
  echo "portable.sh: refusing to overwrite existing output: $out/ozma-js" >&2
  exit 1
fi
install -m 0755 -- "$host_bin" "$out/ozma-js"

runtime_env=(
  "HOME=$tmp/home"
  "TMPDIR=$tmp"
  "PATH=/usr/bin:/bin"
  "LANG=C.UTF-8"
)
version=$(env -i "${runtime_env[@]}" "$out/ozma-js" --version)
[[ "$version" == "v$NODE_VERSION" ]] || {
  echo "portable.sh: unexpected embedded Node version: $version" >&2
  exit 1
}
probe=$(env -i "${runtime_env[@]}" "$out/ozma-js" -e 'process.stdout.write(process.versions.node + " " + process.versions.modules)')
[[ "$probe" == "$NODE_VERSION $NODE_MODULE_VERSION" ]] || {
  echo "portable.sh: unexpected embedded Node/ABI probe: $probe" >&2
  exit 1
}
if command -v ldd >/dev/null 2>&1; then
  resolved=$(ldd "$out/ozma-js" | awk '/libnode\.so\.137/ { print $3; exit }')
  [[ "$resolved" == "$libnode_out/libnode.so.137" ]] || {
    echo "portable.sh: host did not resolve libnode from $libnode_out: ${resolved:-missing}" >&2
    exit 1
  }
fi

echo "Built $out/ozma-js (Node $version, ABI $NODE_MODULE_VERSION; libnode in $libnode_out)" >&2
echo "$out/ozma-js"
