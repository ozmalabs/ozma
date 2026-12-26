# Synthetic Media library instrumentation

Standalone, test-only Android application (`labs.ozma.libraryfixture`), independent of the production Gradle build. Both activities are non-exported. No launcher, permissions, backend, enrollment, network transport or production navigation. A frozen copy of the catalog parser, episode traversal, presenter and screen keeps this test hermetic. Changes here do not update the app. A pass covers this fixture only.

Within a selected show, each loaded episode card is a single-choice control. Its border and selected semantics follow the scoped provider item key as pages reorder. The journey selects Finale before loading the second page, checks that it stays selected, switches between the two Echo editions, then returns to Shows and selects the other show's episode. Back returns to the original results without an episode selection. This fixture-local choice does not open playback or save a viewer preference.

The separate `VideoInstrumentation` runner uses Android MediaPlayer to play a generated 12-second AVC clip with silent AAC. It checks red, green and blue TextureView samples, pause stability, a six-second seek, resume, stop and release. Generate the asset with FFmpeg and ffprobe before packaging. Keep the generated MP4 out of Git.

The platform `LibraryInstrumentation` targets its own package. It runs the real Composable in two logical viewports (360×900 and 840×900 dp, font scale 1, scaled to the window). The synthetic journey checks the missing viewer heading, disabled blank search, empty movies, Unicode search, failure and retry, column layout, same-name shows, episode ordering, duplicate editions across pages, Back and a second show whose first page has no matching rows. The runner drives Compose semantics, not physical taps. It has five-second per-condition deadlines. No AndroidX test orchestrator or app-under-test APK is needed.

`AudioInstrumentation` plays a second generated clip muted. It checks default English selection, switching to French, retaining French across a six-second seek and switching back to English. The verifier checks the selected track indices and advancing media time. This does not measure decoded PCM or audible output.

## Build and verify without a device

Use JDK 17, Gradle 8.11.1, Android SDK platform 35 and build tools 34.0.0/35.0.0. Dependencies must already be staged for offline Gradle use (AGP 8.7.2, Kotlin 2.0.21, Compose BOM 2024.10.01). From the repository root:

```bash
set -euo pipefail
cd tests/e2e-mobile/media-fixture
python3 -I -B generate_timing.py
python3 -I -B generate_audio.py
python3 -B -m unittest discover -s ../../unit -p test_library_instrumentation.py
gradle --offline --no-daemon --no-parallel --max-workers=2 clean testDebugUnitTest assembleDebug
apk=build/outputs/apk/debug/media-fixture-debug-unsigned.apk
test -s "$apk"
"$ANDROID_HOME/build-tools/35.0.0/aapt" dump xmltree "$apk" AndroidManifest.xml
```

Default debug builds are unsigned. Inspect the packaged manifest for `testOnly=true`, no permissions, two non-exported activities and three self-targeted runners. Do not install this unsigned artifact.

## Hosted emulator handoff (separate, authorized test job only)

Use a clean ephemeral hosted runner with no production signing configuration. Provide a booted, unlocked disposable API 35 x86_64 emulator on emulator-5554 with English locale and animations off. The fixture has no network permission. The following assumes Bash/GNU timeout, Gradle, Python 3 and platform-tools on PATH. Only this opt-in build uses the runner's disposable AGP debug signer. Never supply release keys. No application login or service is needed.

```bash
set -euo pipefail
cd tests/e2e-mobile/media-fixture
python3 -I -B generate_timing.py
python3 -I -B generate_audio.py
python3 -B -m unittest discover -s ../../unit -p test_library_instrumentation.py
gradle --no-daemon --no-parallel --max-workers=2 -PemulatorDebugSigning=true clean testDebugUnitTest assembleDebug
bash run.sh
```

The Android runner finishes with `Activity.RESULT_OK` (`INSTRUMENTATION_CODE: -1`) only when both widths succeed. The verifier requires command exit 0, exactly one `360dp=passed` and one `840dp=passed` bundle result, and the final OK code. The script prints the transcript for review and uninstalls the fixture on exit. A build or JVM pass alone cannot establish a rendered journey.
