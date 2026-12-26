#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
apk=build/outputs/apk/debug/media-fixture-debug.apk
pkg=labs.ozma.libraryfixture
device=(adb -s emulator-5554)
test -s "$apk"
"${device[@]}" install -t "$apk"
trap '"${device[@]}" uninstall "$pkg" >/dev/null || true' EXIT
status=0
timeout 180s "${device[@]}" shell am instrument -w -r "$pkg/$pkg.LibraryInstrumentation" >build/instrumentation.txt || status=$?
cat build/instrumentation.txt
python3 -B ../../../scripts/check_library_instrumentation.py --exit-code "$status" <build/instrumentation.txt
