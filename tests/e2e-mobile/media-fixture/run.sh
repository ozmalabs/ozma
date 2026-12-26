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
status=0
timeout 90s "${device[@]}" shell am instrument -w -r "$pkg/$pkg.VideoInstrumentation" >build/video-instrumentation.txt || status=$?
cat build/video-instrumentation.txt
python3 -B ../../../scripts/check_library_instrumentation.py --video --exit-code "$status" <build/video-instrumentation.txt
status=0
timeout 90s "${device[@]}" shell am instrument -w -r "$pkg/$pkg.AudioInstrumentation" >build/audio-instrumentation.txt || status=$?
cat build/audio-instrumentation.txt
python3 -B ../../../scripts/check_library_instrumentation.py --audio --exit-code "$status" <build/audio-instrumentation.txt
status=0
timeout 90s "${device[@]}" shell am instrument -w -r "$pkg/$pkg.SubtitleInstrumentation" >build/subtitle-instrumentation.txt || status=$?
cat build/subtitle-instrumentation.txt
python3 -B ../../../scripts/check_library_instrumentation.py --subtitle --exit-code "$status" <build/subtitle-instrumentation.txt
