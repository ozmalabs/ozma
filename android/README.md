# Ozma Mobile Console (Android)

This is the Android client development tree. Its intended scope includes mesh
onboarding, streaming, approvals, dashboards and hardware inspection. The build
variants below describe packaging targets. To qualify a device, follow the
[mobile session plan](../docs/android-app-plan.md): verify enrolment and a
read-only session through rotation, suspension and a network change. Check
fresh authorization before control. Record camera and microphone results
separately. Store listing and device availability need independent confirmation.

## Distribution Flavors (`foss` vs `play`)

`android/app/build.gradle.kts` defines two `distribution` product flavors:

| Flavor | Application ID | Play Integrity | Google Play Dependencies | Target Store |
| --- | --- | --- | --- | --- |
| `foss` | `labs.ozma.android.foss` | `PLAY_INTEGRITY_ENABLED = false` | None (zero Google Play blobs) | F-Droid / direct APK |
| `play` | `labs.ozma.android` | `PLAY_INTEGRITY_ENABLED = true` | `com.google.android.play:integrity:1.4.0` (`playImplementation`) | Google Play Store |

- Use `assembleFossRelease` / `assembleFossDebug` for F-Droid and FOSS builds.
- Use `bundlePlayRelease` / `bundlePlayDebug` for Google Play App Bundles.
- Fastlane / F-Droid store metadata lives in [`android/metadata/en-US/`](metadata/en-US/) and [`android/fdroid/labs.ozma.android.yml`](fdroid/labs.ozma.android.yml).

## Prerequisites & `cargo-ndk` Setup

1. **JDK 17** and **Android SDK** (`compileSdk = 35`, `minSdk = 26`, `targetSdk = 35`) with **NDK `27.2.12479018`** (`ANDROID_NDK_HOME`).
2. **Rust targets** and **`cargo-ndk`**:

   ```bash
   rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
   cargo install cargo-ndk --locked
   ```

3. **Build native JNI libraries** (`ozma-android-ffi` with the `jni` feature) from the repository root:

   ```bash
   cargo ndk \
     -t arm64-v8a \
     -t armeabi-v7a \
     -t x86_64 \
     -o android/app/src/main/jniLibs \
     build --release -p ozma-android-ffi --features jni
   ```

4. **Run unit tests, lint, and builds** from `android/`:

   ```bash
   gradle testFossDebugUnitTest testPlayDebugUnitTest lintFossDebug assembleFossDebug assembleFossRelease bundlePlayDebug
   ```

## Release Signing (`OZMA_KEYSTORE_*`)

`android/app/build.gradle.kts` configures the `release` signing config from environment variables. If `OZMA_KEYSTORE_PATH` is unset or blank, release builds fall back to the debug keystore.

Set all four variables before running `assembleFossRelease` or `bundlePlayRelease` for distribution:

```bash
export OZMA_KEYSTORE_PATH=/path/to/ozma-release.jks
export OZMA_KEYSTORE_PASSWORD='...'
export OZMA_KEY_ALIAS='ozma-release'
export OZMA_KEY_PASSWORD='...'
```

## Live Controller & Node Testing

1. Start the Ozma controller and generate an enrollment QR URI (`POST /api/v1/mobile/enrollment-tokens`), producing an `ozma-enroll://v1/...` deep link.
2. Install the `fossDebug` APK on an Android device or emulator (`adb install android/app/build/outputs/apk/foss/debug/app-foss-debug.apk`).
3. Open **Fleet** -> tap **Enroll QR** (or open **Enroll** directly) and scan the QR code or paste the `ozma-enroll://v1/...` URI, or configure the controller URL and SPKI pin in **Settings**.
4. Verify:
   - WireGuard tunnel comes up on the allocated `10.202.x.y` address and mTLS client certificate is stored in Android Keystore.
   - **Fleet** displays live nodes and Display IR dashboards, and **KVM** streams video/audio and forwards HID/clipboard events.
   - **Approvals** lists pending `ozma-agent` actions and records approve/deny decisions.
   - **Devices** lists enrolled mobile devices, supports certificate renewal (`POST /api/v1/mobile/renew`), and revokes devices (`DELETE /api/v1/mobile/devices/{id}`).
5. Run the controller-side Android lifecycle E2E test suite from the repository root:

   ```bash
   python3 -m pytest tests/unit/controller/test_mobile_enrollment.py -v
   ```
