# Ozma Android Application Plan

> **Goal:** Build a native Android client & operator console for Ozma that reuses Ozma's platform-neutral Rust core (`ozma-client-core`, `ozma-transport`, `ozma-protocol`, `ozma-auth`, `ozma-display-ir`), implements the mobile security & WireGuard model already specified in `docs/security.md`, and targets **both** Google Play (AAB with Play Integrity) and direct APK / F-Droid builds (with Play Integrity optional).

---

## 1. Grounding in Existing Ozma Plans & Codebase

| Existing Spec / Crate | What Already Exists | What Android Uses / Extends |
|---|---|---|
| `docs/security.md` (§ Hardware-Backed Key Storage, Enrollment, Lifecycle, Attestation) | Full spec for `ozma-enroll://v1/<token>/<fingerprint>/<endpoint>`, Android Keystore (StrongBox / TEE P-256 mTLS + X25519 WireGuard), Android Key Attestation, Play Integrity, `10.202.0.0/16` subnet, 30-day cert + day-15 `WorkManager` renewal, `/api/v1/mobile/*` | Implement Android client side **and** the `/api/v1/mobile/*` endpoints in `controller/` |
| `docs/display-client.md` | Display client architecture, Reverse HID, sources (Node HLS/WebRTC, Agent, Camera, Display IR), Display Stick onboarding via mobile QR scan | Mobile consumer + Reverse HID touch/keyboard + Display Stick / SBC QR onboarding |
| `ozma-client-core` | Platform-neutral channel framing, video reassembly, session state (`ozma-protocol` + `ozma-transport` with `default-features = false`) | Shared Rust session core compiled for Android ABI targets via `cargo-ndk` |
| `ozma-transport` | QUIC (`quinn` + `rustls` + `ring`) and WebTransport; explicitly uses `ring` (not `aws-lc`) for clean cross-compilation | Direct QUIC/mTLS dataplane + control transport from Rust on Android |
| `ozma-protocol` & `ozma-auth` | Canonical input/display/audio wire types, scoped tokens, consent policy | Shared wire types & token validation in `ozma-android-ffi` |
| `ozma-display-ir` | Pure-Rust Display IR + Physical Scene IR (`scene.rs`) | Native Jetpack Compose widget renderer for Ozma dashboards & status cards |
| `ozma-agent-ui` | Agent approval client (`/api/v1/status`, `/api/v1/approvals/pending`, approve/deny/always-allow) | Mobile Agent Approval companion UI + foreground/background notification alerts |

> **Crate boundary rule:** Android must **not** depend on `ozma-playback` or `ozma-audio` ALSA/PipeWire backends (Linux-only). Video decode and audio output on Android go through `android.media.MediaCodec` (hardware H.264/H.265 -> `Surface`) and `AAudio` / `AudioTrack`, fed by frames reassembled in `ozma-client-core`.

---

## 2. Repository Layout & Tech Stack

```text
ozma/
├── ozma-android-ffi/          # Rust workspace member (cdylib + staticlib + rlib)
│   ├── Cargo.toml             # ozma-client-core, ozma-transport (quic), ozma-protocol, ozma-auth, ozma-display-ir
│   └── src/
│       ├── lib.rs             # C-ABI / FFI exports + Rust session handle registry
│       ├── session.rs         # QUIC/mTLS session lifecycle + video/audio frame callbacks
│       ├── input.rs           # Touch/trackpad/keyboard -> ozma-protocol InputEvent
│       ├── enrollment.rs      # ozma-enroll://v1 parser + CSR / key attestation payload builder
│       └── display_ir.rs      # Display IR JSON -> flat render tree
└── android/                   # Gradle (Kotlin + Jetpack Compose) project
    ├── app/
    │   ├── build.gradle.kts   # Min SDK 26 (Android 8.0), Target SDK 35, Compose BOM, CameraX, WorkManager
    │   │                      # Product flavors: `play` (with Play Integrity) and `foss` (direct APK / F-Droid)
    │   └── src/main/kotlin/labs/ozma/android/
    │       ├── crypto/        # Android Keystore (StrongBox/TEE P-256, API 31+ X25519 or AES-GCM wrapped) + Key Attestation
    │       ├── vpn/           # WireGuard GoBackend (VpnService) for 10.202.0.0/16 tunnel
    │       ├── network/       # OkHttp/mTLS controller REST client + Rust FFI QUIC bridge
    │       ├── media/         # MediaCodec Surface decoder + AudioTrack/AAudio PCM sink
    │       ├── input/         # Direct-touch, relative trackpad, multi-touch gestures, modifier bar, BIOS macro keys
    │       ├── workers/       # WorkManager day-15 cert renewal + expiry notifications (7d / 3d)
    │       └── ui/            # Compose screens: Fleet, KVM Console, Approvals, Onboarding QR/NFC, Devices, Settings
    └── gradle/
```

---

## 3. Core Architecture

1. **Rust-first networking & protocol:** All Ozma binary framing (`ozma-protocol`), QUIC streams (`ozma-transport`), video reassembly (`ozma-client-core`), and Display IR parsing (`ozma-display-ir`) stay in Rust via `ozma-android-ffi` so wire behavior cannot drift from desktop/node Rust code.
2. **Android-native media & VPN:**
   - **WireGuard:** `com.wireguard.android:tunnel` (`GoBackend` + `VpnService`) with split-tunnel `AllowedIPs` (`10.200.0.0/16`, `10.201.0.0/16`, `10.202.0.0/16`, `10.203.0.0/16`, or controller-pushed routes) so normal internet traffic stays off the mesh unless configured.
   - **Video/Audio:** `MediaCodec` (`video/avc` & `video/hevc`) with low-latency flags (API 30+) rendering directly to a Compose `SurfaceView` / `AndroidExternalSurface`, plus `AudioTrack` (`ENCODING_PCM_16BIT`, 48 kHz stereo).
3. **Hardware-backed identity (`docs/security.md`):**
   - P-256 mTLS keypair generated in `KeyStore.getInstance("AndroidKeyStore")` with `setAttestationChallenge(nonce)` and `setIsStrongBoxBacked(true)` (falling back to TEE if StrongBox is absent).
   - X25519 WireGuard private key stored in Keystore on API 31+ where supported, or AES-256-GCM encrypted using a hardware-backed Keystore wrapping key.
   - TLS session resumption disabled on mTLS clients so `DELETE /api/v1/mobile/devices/{id}` revocations take effect immediately.
4. **Dual Distribution Flavors (`play` + `foss`):**
   - `play` flavor: Google Play AAB, attaches Play Integrity API verdict during enrollment.
   - `foss` flavor: Direct APK / F-Droid reproducible build with zero proprietary Google Play Services dependencies; relies on Android Key Attestation + single-use QR enrollment token.

---

## 4. Phased Implementation Plan

### Phase 0: Controller Mobile API & Rust FFI Foundation
- **Controller (`controller/`):**
  - Implement `/api/v1/mobile/enroll` (`POST`), `/api/v1/mobile/renew` (`POST`, mTLS-authenticated), `/api/v1/mobile/devices` (`GET`), `/api/v1/mobile/devices/{id}` (`GET`, `DELETE` with immediate WG peer + cert serial revocation), and QR token generator (`ozma-enroll://v1/<token>/<fingerprint>/<endpoint>`, 160-bit token, 10-min TTL, single-use).
  - Implement Android Key Attestation chain verification + Play Integrity verdict recording (`require_device_integrity` policy toggle).
  - Allocate mobile WireGuard peers from `10.202.0.0/16` (excluded from `wireguard_bypass_subnets`).
- **Rust (`ozma-android-ffi`):**
  - Scaffold `ozma-android-ffi` in root `Cargo.toml`, export C-ABI FFI + safe Rust core for enrollment URI parsing, input translation, session control, video/audio frame callbacks, and Display IR layout parsing.

### Phase 1: Android App Scaffold, Enrollment, WireGuard & Cert Lifecycle
- Gradle Kotlin + Compose project (`android/`) with `play` and `foss` product flavors.
- QR scanner (`CameraX` + barcode analyzer) parsing `ozma-enroll://v1/...` + manual URL fallback.
- Keystore P-256 + X25519 provisioning, Key Attestation chain extraction, and `POST /api/v1/mobile/enroll`.
- WireGuard `VpnService` activation + persistent tunnel status notification.
- `WorkManager` periodic task starting at day 15 (`NetworkType.CONNECTED`, exponential backoff) calling `POST /api/v1/mobile/renew` over mTLS, plus 7-day and 3-day expiry notifications.

### Phase 2: Fleet Console, Power/RPA Controls & Mobile KVM
- **Fleet & Node List:** Live status (online/offline, mesh IP, hardware target e.g. Milk-V Duo S / Raspberry Pi / PiKVM / NanoKVM), active console indicator, and power/RPA actions (`power_on`, `power_off`, `reset`, `set_boot_usb`).
- **KVM Console View:**
  - Hardware `MediaCodec` H.264/H.265 `SurfaceView` with pinch-to-zoom & pan.
  - Switchable pointer modes: **Direct Touch** (absolute HID), **Trackpad** (relative HID + two-finger scroll + tap-to-click), and **View-Only**.
  - On-screen **KVM Toolbar**: sticky modifiers (`Ctrl`, `Alt`, `Super`, `Shift`), `Esc`, `Tab`, `Del`, `F1`–`F12`, `Ctrl+Alt+Del`, `Enter BIOS`, soft-keyboard bridge, clipboard sync, and audio toggle.

### Phase 3: Agent Approvals, Display IR & Device Onboarding
- **Agent Approvals:** Poll/subscribe to pending `ozma-agent` actions across enrolled workstations; surface notifications with `Approve`, `Deny`, and `Always Allow`, plus agent `Pause`/`Resume`.
- **Native Display IR:** Render `ozma-display-ir` layouts natively in Jetpack Compose (`ozma-display-ir` parsed in Rust).
- **First-Boot Onboarding:** Scan QR (or NFC tap) from a fresh **Ozma Display Stick** or SBC/KVM node (`ozma-target`) to approve and push mesh config in <60s.

### Phase 4: Release Pipeline, Play Integrity & Optional Phone-as-Node
- `play` flavor Play Integrity API integration + `foss` flavor F-Droid metadata.
- Optional **Phone-as-Node / USB OTG** utilities (per `docs/routing/graph-primitives.md` §2.9).
- GitHub Actions workflow (`android.yml`) building `ozma-android-ffi` (`cargo-ndk`) + running `./gradlew testDebugUnitTest lintDebug` + packaging `foss` APK and `play` AAB.

---

## 5. Verification & CI Strategy

| Layer | Checks |
|---|---|
| **Rust (`ozma-android-ffi`)** | `cargo test -p ozma-android-ffi`, `cargo clippy -- -D warnings`, `cargo ndk` ABI compile checks |
| **Controller (`/api/v1/mobile/*`)** | `pytest` unit tests covering single-use 10-min QR tokens, `10.202.0.0/16` IP allocation, key attestation verification, day-15 mTLS renewal, and immediate `DELETE` revocation |
| **Android (`android/`)** | `./gradlew testFossDebugUnitTest testPlayDebugUnitTest lintDebug` + `./gradlew assembleFossDebug bundlePlayDebug` |

---

## 6. Implementation Status

All planned phases (Phases 0–4) are implemented across the controller, Rust FFI, Android app, and CI:

- **Phase 0 — Controller Mobile API & Rust FFI Foundation:**
  - `controller/mobile_enrollment.py` (wired in `controller/api.py`, covered by `tests/unit/controller/test_mobile_enrollment.py`) implements `/api/v1/mobile/enroll`, `/api/v1/mobile/renew`, `/api/v1/mobile/devices`, `/api/v1/mobile/devices/{id}`, QR enrollment token generation (`ozma-enroll://v1/...`), Key Attestation / Play Integrity handling, and `10.202.0.0/16` WireGuard peer allocation.
  - `ozma-android-ffi` (`src/lib.rs`, `session.rs`, `input.rs`, `enrollment.rs`, `display_ir.rs`, `jni_bridge.rs`) provides the C-ABI / JNI bridge over `ozma-client-core`, `ozma-transport`, `ozma-protocol`, `ozma-auth`, and `ozma-display-ir`.
- **Phase 1 — Android Scaffold, Enrollment, WireGuard & Cert Lifecycle:**
  - `android/` Gradle project with `foss` and `play` flavors (`android/app/build.gradle.kts`), `KeystoreIdentityManager.kt`, `MobileEnrollmentClient.kt`, `OzmaVpnManager.kt`, `CertRenewalWorker.kt` (WorkManager certificate renewal & expiry notifications), and `OzmaNative.kt`.
- **Phase 2 — Fleet Console, Power/RPA Controls & Mobile KVM:**
  - `ControllerFleetClient.kt`, `KvmMediaPipeline.kt`, `KvmInputController.kt`, `KvmViewportTransform.kt`, and `OzmaApp.kt` / `MainActivity.kt` (including `FleetScreen`, `KvmConsoleScreen`, `ApprovalsScreen`, `EnrollQrScreen`, `DevicesScreen`, and `SettingsScreen`).
- **Phase 3 — Agent Approvals, Display IR & Device Onboarding:**
  - `ApprovalPollWorker.kt`, `DisplayIrRenderer.kt` (native Compose Display IR rendering), `QrAndNfcOnboarding.kt`, and CameraX + ZXing `QrImageAnalyzer.kt`.
- **Phase 4 — Release Pipeline, Play Integrity, Phone-as-Node & USB OTG:**
  - Flavor-specific `IntegrityProvider.kt` (`play` and `foss` source sets) + `IntegrityVerdict.kt`, and F-Droid metadata (`android/metadata/en-US/`).
  - **Phone-as-Node & USB OTG:** `PhoneAsNode.kt`, `PhoneNodeService.kt`, audio/video uplinks (`PhoneAudioCapture.kt`, `PhoneAudioUplink.kt`, `PhoneCameraCapture.kt`), `UsbOtgProvisioner.kt`, and `UsbSerialConsole.kt`.
  - **Verification & CI:** Unit tests under `android/app/src/test/kotlin/labs/ozma/android/` and `.github/workflows/android.yml` (`rust-ffi` via `cargo-ndk` + `android-gradle` running `testFossDebugUnitTest`, `testPlayDebugUnitTest`, `lintFossDebug`, `foss` APK builds `assembleFossDebug` / `assembleFossRelease`, and `play` AAB build `bundlePlayDebug`).
