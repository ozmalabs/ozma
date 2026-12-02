# Windows Default Audio Policy API Audit

**Reviewed:** 2026-12-03

**Scope:** Supported Windows APIs for honoring Ozma's `follow_system` and
`keep_selected_routes` intent after endpoint changes, and for assigning a
persistent endpoint to an arbitrary application.

## Findings

- The documented MMDevice enumerator supports enumerating endpoints, reading
  the current default endpoint, and registering endpoint notifications. Its
  documented method list has no operation for setting the default. Ozma uses
  these APIs for observation only.
- Microsoft's default-endpoint guidance directs users to select a default in
  Windows Settings or the Sound control panel. Windows 10 and later also have
  per-application endpoint preferences in App volume and device preferences;
  the public Core Audio API documentation does not provide an API for an
  unrelated process to create or replace those user preferences.
- Documented WASAPI stream switching is an application responsibility. A
  client that opened the default endpoint can listen for device/session events
  and reopen its own stream. This cannot redirect a third-party application's
  existing stream from Ozma.
- `IAudioSessionControl` and `ISimpleAudioVolume` permit session grouping and
  session volume/mute control. They do not select a different endpoint for an
  existing third-party session.
- The Windows audio subsystem selects only active endpoints. Microsoft's
  documented selection behavior may choose a different default as endpoint
  availability changes, even after a user's prior selection. Endpoint
  notifications report those changes but do not veto them.

## Safe implementation direction

Keep the saved policy as durable Ozma intent and report the observed default,
selected target presence, and native event status. With the current supported
API surface, `keep_selected_routes` cannot silently be represented as enforced
and Ozma cannot restore the global default or mutate Windows' per-app saved
preferences through MMDevice/WASAPI. The current Settings links and explicit
per-app output controls are valid user-mediated recovery paths.

The current tree also has a user-mode experimental relay for saved app-to-
output and one-source bus routes. It captures a process tree, uses a polled
session-mute lease, and renders to a selected WASAPI endpoint. This is a useful
opt-in trial path without a virtual driver, but it does not reassign the
application's existing stream, guarantee duplicate-free playback, survive a
transient PID change as durable routing, or enforce the global default policy.
Its API and graph continue to report `experimental: true` and
`applies_routes: false`; it does not satisfy the `KeepSelectedRoutes` release
gate. Windows Settings links remain the supported manual workaround for
per-app output preference and default-device recovery.

To make routes independent of Windows' global default, the supported product
path is a stable Ozma virtual endpoint that applications choose as their
output, with Ozma routing its streams in user mode. This requires a qualified
and distributable virtual audio driver and does not silently capture or
redirect arbitrary apps. Apps that choose their own device or exclusive/private
paths remain outside that routing contract.

Do not add a dependency on undocumented `IPolicyConfig` interfaces or registry
state to claim policy enforcement. Such a path would need a separate explicit
compatibility decision, Windows-version coverage, and recovery behavior; it is
not a supported API-based release gate.

## Release gate

The `Keep my routes` enforcement requirement remains open until the virtual
endpoint and route engine can preserve selected outputs through real endpoint
removal/default changes on supported Windows hardware. Validate that behavior
on a Windows 11 host after driver qualification. Until then, route/default
policy remains desired intent, the common graph keeps `applies_routes: false`,
and user-facing controls must not imply that Ozma prevented a Windows default
change.

## Microsoft references

- [IMMDeviceEnumerator interface and methods](https://learn.microsoft.com/en-us/windows/win32/api/mmdeviceapi/nn-mmdeviceapi-immdeviceenumerator)
- [MMDevice endpoint notifications](https://learn.microsoft.com/en-us/windows/win32/coreaudio/device-events)
- [Windows 10 default endpoint selection and per-application preference](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/default-audio-endpoint-selection)
- [Getting the default endpoint and implementing stream routing](https://learn.microsoft.com/en-us/windows/win32/coreaudio/getting-the-default-device-endpoint-for-stream-routing)
- [IAudioSessionControl interface](https://learn.microsoft.com/en-us/windows/win32/api/audiopolicy/nn-audiopolicy-iaudiosessioncontrol)
