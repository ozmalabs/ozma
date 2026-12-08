#!/bin/sh
# Replay against synthetic sysfs: pass the executable, optionally prefixed
# with a userspace emulator and its options.
set -eu

if [ "$#" -eq 0 ]; then
    echo "usage: $0 [runner args...] BEAGLEBONE_BLACK_ADC" >&2
    exit 2
fi

root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
adc="$root/devices/platform/adc"
channel="$adc/iio:device7/in_voltage0_raw"
iio="$root/bus/iio/devices"
board="$root/firmware/devicetree/base"
mkdir -p "$adc/iio:device7" "$adc/of_node" "$iio/iio:device0" "$board"
printf 'ti,am335x-bone-black\000ti,am335x-bone\000' > "$board/compatible"
printf 'ti,am3359-adc\000' > "$adc/of_node/compatible"
ln -s ../../../devices/platform/adc/iio:device7 "$iio/iio:device7"
printf '456\n' > "$iio/iio:device0/in_voltage0_raw"
printf '1234\n' > "$channel"

if [ "$("$@" --fixture "$root")" != '{"raw":1234}' ]; then
    echo 'AIN0 output differs from the existing ADC reference fixture' >&2
    exit 1
fi

expect_failure() {
    expected=$1
    mode=$2
    shift 2
    if "$@" "$mode" "$root" > "$root/stdout" 2> "$root/stderr"; then
        echo "unexpected success: $mode ($expected)" >&2
        exit 1
    fi
    if [ -s "$root/stdout" ] || ! grep -qF "$expected" "$root/stderr"; then
        cat "$root/stdout" "$root/stderr" >&2
        exit 1
    fi
}

# An unreadable value would fail during Step; composition errors must win.
printf '4096\n' > "$channel"
expect_failure 'MissingGrantedCapability' --fixture-denied "$@"
expect_failure 'ModuleAbiMismatch' --fixture-incompatible "$@"
expect_failure 'expected a 12-bit unsigned raw value' --fixture "$@"

second="$root/devices/platform/second-adc"
mkdir -p "$second/iio:device8" "$second/of_node"
cp "$adc/of_node/compatible" "$second/of_node/compatible"
cp "$channel" "$second/iio:device8/in_voltage0_raw"
ln -s ../../../devices/platform/second-adc/iio:device8 "$iio/iio:device8"
expect_failure 'ambiguous AM335x AIN0 binding' --fixture "$@"
rm "$iio/iio:device8" "$channel"
expect_failure 'HAL capability adc.read is missing' --fixture "$@"

printf 'ti,am335x-bone\000' > "$board/compatible"
expect_failure 'expected a BeagleBone Black device tree' --fixture "$@"
echo 'BeagleBone Black AIN0 fixture passed'
