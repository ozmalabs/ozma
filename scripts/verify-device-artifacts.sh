#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
#
# Verify released Device IR artifacts against a pinned ML-DSA-65 trust store.
# This is a post-sign gate: it never signs, never reads private key material,
# and fails if any artifact is unsigned, tampered, revoked or signed by an
# unknown key.
#
# When dist/device-ir does not exist, the script verifies the committed
# cross-language fixture with the fixture's public key. That keeps the check
# runnable on a developer tree without release artifacts; it never runs after
# a release signing step, where dist/device-ir must exist.
set -euo pipefail

usage() {
    cat <<'EOF'
Usage: scripts/verify-device-artifacts.sh [OPTIONS]

Verifies every *.device-artifact.json in dist/device-ir (or --dir) against
trusted ML-DSA-65 keys.

Options:
  --dir DIR                  artifact directory (default: dist/device-ir)
  --fixtures                 verify tests/fixtures/crypto/device-ir instead
  --trusted-keys VALUE       KEY_ID=HEX[@not-before[@not-after]] entries,
                             comma/semicolon separated
  --trusted-key-file PATH    file containing trusted-key entries
  --revoked-keys VALUE       revoked key ids, comma/semicolon separated
  --revoked-signatures VALUE revoked ML-DSA-65 signatures (hex)
  --now UNIX_SECONDS         verification time (default: current time)
  --bin-dir DIR              directory containing ozma-device-verify
                             (default: target/release, then target/debug)
  -h, --help                 show this help

Environment:
  OZMA_DEVICE_IR_TRUSTED_KEYS, OZMA_DEVICE_IR_REVOKED_KEYS and
  OZMA_DEVICE_IR_REVOKED_SIGNATURES are passed through to the verifier.
EOF
}

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

artifact_dir="${OZMA_DEVICE_IR_DIST_DIR:-dist/device-ir}"
bin_dir="${OZMA_DEVICE_IR_BIN_DIR:-}"
fixtures=0
trusted_keys="${OZMA_DEVICE_IR_TRUSTED_KEYS:-}"
trusted_key_file=""
revoked_keys="${OZMA_DEVICE_IR_REVOKED_KEYS:-}"
revoked_signatures="${OZMA_DEVICE_IR_REVOKED_SIGNATURES:-}"
now=""

while [ "$#" -gt 0 ]; do
    case "$1" in
        --dir)
            [ "$#" -ge 2 ] || { echo "--dir requires a directory" >&2; exit 2; }
            artifact_dir="$2"
            shift
            ;;
        --fixtures)
            fixtures=1
            ;;
        --trusted-keys)
            [ "$#" -ge 2 ] || { echo "--trusted-keys requires a value" >&2; exit 2; }
            trusted_keys="$2"
            shift
            ;;
        --trusted-key-file)
            [ "$#" -ge 2 ] || { echo "--trusted-key-file requires a path" >&2; exit 2; }
            trusted_key_file="$2"
            shift
            ;;
        --revoked-keys)
            [ "$#" -ge 2 ] || { echo "--revoked-keys requires a value" >&2; exit 2; }
            revoked_keys="$2"
            shift
            ;;
        --revoked-signatures)
            [ "$#" -ge 2 ] || { echo "--revoked-signatures requires a value" >&2; exit 2; }
            revoked_signatures="$2"
            shift
            ;;
        --now)
            [ "$#" -ge 2 ] || { echo "--now requires Unix seconds" >&2; exit 2; }
            now="$2"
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

fixture_dir="tests/fixtures/crypto/device-ir"
fixture_key_id="ozma-vector-key-1"

if [ "$fixtures" -eq 1 ]; then
    artifact_dir="$fixture_dir"
elif [ ! -d "$artifact_dir" ]; then
    if [ -d "$fixture_dir" ]; then
        echo "no release artifacts at $artifact_dir; verifying committed crypto fixture instead" >&2
        artifact_dir="$fixture_dir"
        fixtures=1
    else
        echo "artifact directory does not exist: $artifact_dir" >&2
        exit 1
    fi
fi

if [ -z "$trusted_keys" ] && [ -z "$trusted_key_file" ]; then
    if [ "$fixtures" -eq 1 ]; then
        if [ ! -f "$fixture_dir/ozma-vector-key-1.pub.hex" ]; then
            echo "fixture public key is missing: $fixture_dir/ozma-vector-key-1.pub.hex" >&2
            exit 1
        fi
        fixture_public_key="$(tr -d '[:space:]' < "$fixture_dir/ozma-vector-key-1.pub.hex")"
        trusted_keys="$fixture_key_id=$fixture_public_key"
    else
        echo "trusted keys are required: pass --trusted-keys/--trusted-key-file" >&2
        echo "or set OZMA_DEVICE_IR_TRUSTED_KEYS" >&2
        exit 2
    fi
fi

resolve_bin() {
    if [ -n "$bin_dir" ]; then
        printf '%s\n' "$bin_dir/ozma-device-verify"
        return
    fi
    for candidate in target/release/ozma-device-verify target/debug/ozma-device-verify; do
        if [ -x "$candidate" ]; then
            printf '%s\n' "$candidate"
            return
        fi
    done
    printf '%s\n' "target/release/ozma-device-verify"
}

verifier="$(resolve_bin)"
if [ ! -x "$verifier" ]; then
    echo "building ozma-device-verify" >&2
    if [ -n "$bin_dir" ]; then
        cargo build --release -p ozma-device-ir --bin ozma-device-verify --target-dir target
    else
        cargo build -p ozma-device-ir --bin ozma-device-verify
    fi
    verifier="$(resolve_bin)"
    if [ ! -x "$verifier" ] && [ -x target/debug/ozma-device-verify ]; then
        verifier="target/debug/ozma-device-verify"
    fi
    if [ ! -x "$verifier" ]; then
        echo "could not build or find ozma-device-verify" >&2
        exit 1
    fi
fi

args=(--trusted-key "$trusted_keys")
if [ -n "$trusted_key_file" ]; then
    args+=(--trusted-key-file "$trusted_key_file")
fi
if [ -n "$revoked_keys" ]; then
    args+=(--revoked-key "$revoked_keys")
fi
if [ -n "$revoked_signatures" ]; then
    args+=(--revoked-signature "$revoked_signatures")
fi
if [ -n "$now" ]; then
    args+=(--now "$now")
fi
args+=("$artifact_dir")

"$verifier" "${args[@]}"
