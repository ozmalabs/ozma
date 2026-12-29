#!/bin/bash
set -eu
# cc-rs adds a Rust target triple which Zig cannot parse. Use the same
# glibc baseline for C headers as for the final link.
args=()
for arg in "$@"; do
    case "$arg" in
        --target=arm*-linux-gnueabihf) continue ;;
        *) args+=("$arg") ;;
    esac
done
exec "${ZIG:-zig}" cc -target arm-linux-gnueabihf.2.31 -mcpu=cortex_a7 "${args[@]}"
