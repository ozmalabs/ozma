# BeagleBone Black Rev C: read-only AIN0 Core preflight

This profile cross-builds the reference `ozma-firmware-core` and the existing
[`adc-input.device.json`](../../../examples/device/adc-input.device.json) for
the BeagleBone Black Rev C's Cortex-A8. It runs as a one-shot Linux armhf
userspace executable: Core validates the composition, initializes the feature
without I/O, and emits one `{"raw":N}` result from four conversions. There is no
periodic scheduler, firmware updater, or programming command in this profile.

**Evidence:** The ARMv7 hard-float build ran with `qemu-arm -cpu cortex-a8` and
synthetic sysfs, producing `{"raw":1234}`, the same output as the existing host
reference and Linux IIO fixtures. The fixture verifies that the HAL selects the
right channel even when an unrelated IIO device has a lower index. It also
exercises missing capability, denied assignment, incompatible Device IR ABI,
out-of-range input, ambiguous mapping, and wrong board family. Errors produce
no stdout. This is a userspace cross-build and target-binding preflight;
Linux driver behavior on the board, electrical behavior, timing, peak memory,
and physical programming and recovery have not been exercised.

## Build and replay

Inputs used: `Cargo.lock`, default firmware Core features, SDK
`v0.1.0-dev.12` (`608f725b5e8ae972baa03741bd6a935ab9ae1e2a`), Rust/Cargo
1.100.1, `armv7-unknown-linux-gnueabihf` Rust standard library, Ubuntu 24.04
cross GCC 13.3.0, binutils 2.42, armhf glibc 2.39, CMake 3.28.3, and QEMU user
8.2.2. A Debian/Ubuntu host can provide `gcc-arm-linux-gnueabihf`,
`libc6-dev-armhf-cross` and `qemu-user`. The following commands assume the Rust
toolchain, SDK checkout, and cached Cargo dependencies are already present.
Run from the Ozma repository root:

```sh
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER=arm-linux-gnueabihf-gcc
export CC_armv7_unknown_linux_gnueabihf=arm-linux-gnueabihf-gcc
cargo build --locked --offline --release --target armv7-unknown-linux-gnueabihf \
    -p ozma-firmware-core --example beaglebone-black-adc

bin="${CARGO_TARGET_DIR:-target}/armv7-unknown-linux-gnueabihf/release/examples/beaglebone-black-adc"
fixture=ozma-firmware-core/examples/beaglebone-black-adc/check-fixture.sh
sh "$fixture" qemu-arm -cpu cortex-a8 -L /usr/arm-linux-gnueabihf "$bin"
qemu-arm -cpu cortex-a8 -L /usr/arm-linux-gnueabihf "$bin" --manifest > /tmp/beaglebone-adc-manifest.json
python3 -m jsonschema -i /tmp/beaglebone-adc-manifest.json \
    sdk/spec/schemas/device/firmware-manifest-v1.schema.json
arm-linux-gnueabihf-size "$bin"
arm-linux-gnueabihf-readelf --version-info "$bin"
```

At the initial preflight revision (`12991b900`), two builds with separate Cargo target directories
produced byte-identical ELFs (SHA-256
`8d820e326141256a32f50b210bb30597f172be1cfd355b7a3836b9c14060b63f`).
The qualification ELF used `/lib/ld-linux-armhf.so.3` and required glibc symbols
through version 2.34. `size` reported 1,469,901 bytes text, 17,672 bytes data,
and 356 bytes BSS. These are static ELF measurements, not peak memory or
flash requirements. Userspace images with older libc need a compatible target
sysroot and a rebuilt executable.

The SDK v1 manifest binds exact source bytes compiled for this preflight:
Core (`lib.rs`, `ozma_ir.rs`, `signing.rs` concatenated in that order), HAL
(`hal.rs`), and the unmodified Device IR JSON. It declares Core ABI 1, HAL ABI
1 and Device IR ABI 7, the exact board model, and only `adc.read`. The Core
checks payload digests against these bytes before initialization. The manifest
is a composition descriptor; it does not sign or attest the linked ELF and
is not a signed firmware release. The SDK's HAL v1 request ABI carries only
logical `adc` and an exact four-conversion request; the HAL owns physical
discovery. It bounds reads to one short raw value each and checks the request
deadline between and after kernel reads. Blocking sysfs reads are governed by
the Linux driver and scheduler; this is not a hard real-time deadline.

## Board-side preflight still to run

1. Identify an authorized BeagleBone Black Rev C before executing anything on
   it. The [board manual's EEPROM format](https://docs.beagleboard.org/boards/beaglebone/black/ch06.html)
   specifies first 16 bytes `aa 55 33 ee 41 33 33 35 42 4e 4c 54 30 30 43 30`
   (`A335BNLT`, `00C0`). Verify against the baseboard EEPROM or review its
   physical revision marking. `--board-rev-c` is an operator assertion of the
   revision; the kernel's `ti,am335x-bone-black` device-tree identifier only
   identifies the board model, and the program checks that identifier.
2. Use an existing armhf Linux image with compatible libc and
   `CONFIG_IIO`, `CONFIG_MFD_TI_AM335X_TSCADC`, and `CONFIG_TI_AM335X_ADC`.
   The booted tree must enable TSCADC and include channel `0` in the ADC child
   node's `ti,adc-channels`. The [Linux v6.12 AM335x ADC driver](https://github.com/torvalds/linux/blob/v6.12/drivers/iio/adc/ti_am335x_adc.c)
   uses unsigned 12-bit indexed IIO voltage channels. Inspect the read-only
   sysfs topology: exactly one `/sys/bus/iio/devices/iio:deviceN` should resolve
   to a child of a platform device with `ti,am3359-adc` in its
   `of_node/compatible` and expose `in_voltage0_raw`. The program rejects
   multiple matching endpoints and does not guess based on `N`.
3. The [P9 header table](https://docs.beagleboard.org/boards/beaglebone/black/ch07.html)
   maps `AIN0` to P9.39 and analog ground to P9.34. Use a reviewed input within
   the board's analog 0–1.8 V range. Run the ELF with `--board-rev-c` using an
   account with read access to the relevant sysfs files. Compare the emitted
   integer with independent reads of `in_voltage0_raw` at a stable input;
   `1234` is the fixture value, not a required physical reading. Record exact
   board revision, kernel/device tree, ELF digest, reference and board samples,
   and command-to-result timing. Programming and recovery require separate
   evidence; this run only reads sysfs.
