#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
apk=build/outputs/apk/debug/media-fixture-debug.apk
pkg=labs.ozma.libraryfixture
device=(adb -s emulator-5554)
test -s "$apk"
"${device[@]}" install -t "$apk"
trap '"${device[@]}" uninstall "$pkg" >/dev/null || true' EXIT
failed=0
run_fixture() {
    local runner=$1 limit=$2 output=$3 status=0
    shift 3
    timeout "$limit" "${device[@]}" shell am instrument -w -r "$pkg/$pkg.${runner}Instrumentation" >"$output" || status=$?
    cat "$output"
    if ! python3 -B ../../../scripts/check_library_instrumentation.py "$@" --exit-code "$status" <"$output"; then
        echo "${runner}Instrumentation failed" >&2
        failed=1
    fi
}
run_fixture Library 180s build/instrumentation.txt
run_fixture Video 90s build/video-instrumentation.txt --video
# Sample window readiness during the existing subtitle run. Never log raw failures.
if ! python3 -I -B ../../../scripts/filter_focus.py --hosted; then
    echo 'SubtitleInstrumentation failed' >&2
    failed=1
fi
run_fixture Lifecycle 90s build/lifecycle-instrumentation.txt --lifecycle
range_status=0
timeout 90s "${device[@]}" shell am instrument -w -r -e rangeAccounting 1 "$pkg/$pkg.RangeInstrumentation" >build/range-instrumentation.txt || range_status=$?
cat build/range-instrumentation.txt
if ! python3 -I -B ../../../scripts/check_range_accounting.py "$range_status" src/main/assets/ozma-timing.mp4 <build/range-instrumentation.txt; then
    echo 'RangeInstrumentation failed' >&2
    failed=1
fi
cache_status=0
timeout 90s "${device[@]}" shell am instrument -w -r -e pageCache 1 "$pkg/$pkg.RangeInstrumentation" >build/cache-instrumentation.txt || cache_status=$?
cat build/cache-instrumentation.txt
if ! python3 -I -B ../../../scripts/check_page_cache.py "$cache_status" src/main/assets/ozma-timing.mp4 <build/cache-instrumentation.txt; then
    echo 'CachedRangeInstrumentation failed' >&2
    failed=1
fi
run_fixture Audio 90s build/audio-instrumentation.txt --audio
run_fixture Pcm 90s build/pcm-instrumentation.txt --pcm
# Keep one installation but use two independent instrumentation processes.
component="$pkg/$pkg.ColdResumeInstrumentation"
save_status=0
timeout 90s "${device[@]}" shell am instrument -w -r -e phase save "$component" >build/cold-save.txt || save_status=$?
cat build/cold-save.txt
if (( save_status != 0 )) || ! grep -Eq '^INSTRUMENTATION_RESULT: cold=save-passed[[:space:]]*$' build/cold-save.txt ||
   ! grep -Eq '^INSTRUMENTATION_CODE: -1[[:space:]]*$' build/cold-save.txt; then
    echo 'Cold resume save failed' >&2
    exit 1
fi
resume_status=0
timeout 90s "${device[@]}" shell am instrument -w -r -e phase resume "$component" >build/cold-resume.txt || resume_status=$?
cat build/cold-resume.txt
python3 -I -B ../../../scripts/check_cold_resume.py --save build/cold-save.txt --save-status "$save_status" \
    --resume build/cold-resume.txt --resume-status "$resume_status" --asset src/main/assets/ozma-timing.mp4
exit "$failed"
