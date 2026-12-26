#!/bin/sh
# android-emulator-runner executes each workflow script line in a separate shell.
set -eu

if [ -z "${E2E_LLM_API_KEY:-}" ] && [ -z "${OPENAI_API_KEY:-}" ] && [ -z "${ANTHROPIC_API_KEY:-}" ]; then
    echo 'Skipping live LLM E2E: no provider configured.'
    exit 0
fi

cd "$(dirname "$0")"
export E2E_ANDROID_DEVICE=emulator-5554
export OZMA_ANDROID_APK=../../android/app/build/outputs/apk/foss/debug/app-foss-debug.apk
exec npm run test:android
