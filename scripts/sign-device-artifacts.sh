#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
#
# Compile and ML-DSA-65-sign every example Device IR artifact for release
# distribution. The private key is supplied only through the environment and is
# staged in a 0600 temporary file that is removed on exit.
set -euo pipefail

usage() {
    cat <<'EOF'
Usage: scripts/sign-device-artifacts.sh [--dry-run] [--output DIR]
                                        [--examples DIR] [--bin-dir DIR]

Requires:
  DEVICE_IR_SIGNING_KEY      32-byte seed (64 hex chars) or 64-byte secret
                             key (128 hex chars)
  DEVICE_IR_SIGNING_KEY_ID   trust-store id written into each signature

Environment overrides:
  OZMA_DEVICE_IR_DIST_DIR    output directory (default: dist/device-ir)
  OZMA_DEVICE_IR_BIN_DIR     directory containing ozma-device-compile and
                             ozma-device-sign (default: target/release)
EOF
}

dry_run=0
output_dir="${OZMA_DEVICE_IR_DIST_DIR:-dist/device-ir}"
examples_dir="${OZMA_DEVICE_IR_EXAMPLES_DIR:-examples/device}"
bin_dir="${OZMA_DEVICE_IR_BIN_DIR:-target/release}"

while [ "$#" -gt 0 ]; do
    case "$1" in
        --dry-run)
            dry_run=1
            ;;
        --output)
            [ "$#" -ge 2 ] || { echo "--output requires a directory" >&2; exit 2; }
            output_dir="$2"
            shift
            ;;
        --examples)
            [ "$#" -ge 2 ] || { echo "--examples requires a directory" >&2; exit 2; }
            examples_dir="$2"
            shift
            ;;
        --bin-dir)
            [ "$#" -ge 2 ] || { echo "--bin-dir requires a directory" >&2; exit 2; }
            bin_dir="$2"
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
    shift
done

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

if [ -z "${DEVICE_IR_SIGNING_KEY:-}" ]; then
    echo "DEVICE_IR_SIGNING_KEY is required (release signing key)" >&2
    exit 2
fi
if [ -z "${DEVICE_IR_SIGNING_KEY_ID:-}" ]; then
    echo "DEVICE_IR_SIGNING_KEY_ID is required (trust-store key id)" >&2
    exit 2
fi
if [[ ! "$DEVICE_IR_SIGNING_KEY" =~ ^[0-9A-Fa-f]{64}$ ]]; then
    echo "DEVICE_IR_SIGNING_KEY must be a 32-byte ML-DSA seed (64 hex characters)" >&2
    exit 2
fi

shopt -s nullglob
specs=("$examples_dir"/*.device.json)
if [ "${#specs[@]}" -eq 0 ]; then
    echo "no Device IR specifications found in $examples_dir" >&2
    exit 1
fi

if [ "$dry_run" -eq 1 ]; then
    echo "dry run: would sign ${#specs[@]} Device IR artifacts from $examples_dir into $output_dir"
    for spec in "${specs[@]}"; do
        echo "  $(basename "$spec" .device.json)"
    done
    exit 0
fi

compile="$bin_dir/ozma-device-compile"
sign="$bin_dir/ozma-device-sign"
if [ ! -x "$compile" ] || [ ! -x "$sign" ]; then
    echo "building Device IR tools into $bin_dir" >&2
    cargo build --release -p ozma-device-ir --bin ozma-device-compile --bin ozma-device-sign
    if [ ! -x "$compile" ] || [ ! -x "$sign" ]; then
        echo "missing executables: $compile / $sign" >&2
        exit 1
    fi
fi

umask 077
key_dir="$(mktemp -d "${TMPDIR:-/tmp}/ozma-device-ir-sign.XXXXXX")"
key_file="$key_dir/signing.key"
cleanup() {
    rm -rf "$key_dir"
}
trap cleanup EXIT
printf '%s' "$DEVICE_IR_SIGNING_KEY" > "$key_file"
chmod 600 "$key_file"

mkdir -p "$output_dir"
for spec in "${specs[@]}"; do
    device_id="$(basename "$spec" .device.json)"
    artifact="$output_dir/$device_id.device-artifact.json"
    "$compile" "$spec" -o "$artifact"
    "$sign" "$artifact" \
        --key-id "$DEVICE_IR_SIGNING_KEY_ID" \
        --signing-key-file "$key_file"
done
echo "signed ${#specs[@]} Device IR artifacts into $output_dir"
