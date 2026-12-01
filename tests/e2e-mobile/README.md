# Ozma Mobile E2E Tests (`e2e-inc/e2e`)

Black-box UI and end-to-end tests for the Ozma Android app (`labs.ozma.android`) using [`e2e-inc/e2e`](https://github.com/e2e-inc/e2e) (`@e2e-dev/mobile` + `agent-device` over ADB).

## Prerequisites

- **Node.js** `22.22.3+` or `24.8.0+`
- **Android SDK + ADB** and a running Android Emulator (`AVD`) or USB-connected Android device
- Built FOSS debug APK (`android/app/build/outputs/apk/foss/debug/app-foss-debug.apk` from CI or `gradle assembleFossDebug`)

## Setup & Run

```bash
cd tests/e2e-mobile
npm install
npx agent-device doctor
adb devices

# Optional: override emulator/device serial or APK path
export E2E_ANDROID_DEVICE=emulator-5554
export OZMA_ANDROID_APK=../../android/app/build/outputs/apk/foss/debug/app-foss-debug.apk

# Run against an Android emulator/device (set your LLM API key on first run)
npm run test:android
```

## Notes

- Kept intentionally separate from `android/` and `Cargo.toml` so `foss` / F-Droid builds remain free of Node dependencies.
- Hardware-only features (StrongBox key attestation, physical NFC taps, live CameraX QR frames, and USB OTG `UsbManager` peripherals) require a physical Android device.
