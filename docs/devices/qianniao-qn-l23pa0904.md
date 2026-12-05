# QianNiao QN-L23PA0904 (Fullhan FH8616) Wi-Fi PTZ camera

Status: research target. Ozma can use the camera's own RTSP and ONVIF services
today. The goal is a complete Ozma image driven by Device IR built from
observed vendor behaviour. No vendor binary is reused.

Source: [QianNiao-FH8616-Camera-Research](https://github.com/Andymas82/QianNiao-FH8616-Camera-Research),
observations from two owner units, November–December 2026. Facts below are
from that repository and are not yet verified by Ozma.

## Device database entry

```yaml
id: qianniao-qn-l23pa0904
type: camera
name: QianNiao QN-L23PA0904 Wi-Fi PTZ camera
vendor: QianNiao
model: QN-L23PA0904
variant: QN-IPC-FH8616, firmware 20250721.1640
tags: [wifi, ptz, low-assurance, research-target]
cpu:
  soc: Fullhan FH8616
  architecture: armv6l        # ARM1176JZF-S class, VFP
camera:
  camera_type: ptz
  sensor: GC2375 MIPI          # reported by vendor diagnostics
  resolutions: [{width: 1280, height: 720}]
  max_framerate: 15            # ~15.25 daylight, ~10 at night (ISP rate)
  night_vision: true
  ptz: {}                      # ranges, speed, and presets not measured
  onvif: true                  # TCP 6688, after SD configuration
  rtsp_url_pattern: "rtsp://{host}:8554/profile0"
  local_storage: true
  poe: false
sources:
  - type: community
    url: https://github.com/Andymas82/QianNiao-FH8616-Camera-Research
    date: 2026-12-02
    method: owner testing, vendor shell diagnostics
confidence: community
```

## Assurance

This camera is a low-assurance device (see [camera recommendations](../cameras.md)).
It is Wi-Fi only, its identity is `software_reported` (MAC address and
`/proc/cpuinfo` read through the vendor shell), and it has no secure boot.
Use it for interactive and non-security video, on an isolated network.

## Current integration

- Local services start only when a FAT32 microSD card holds
  `.appcfg/QN-L23PA0904/app.cfg`. Without the card, the camera boots and joins
  Wi-Fi but RTSP, ONVIF, and the research SSH service are unavailable on the
  tested card-free boot. RTSP and ONVIF startup from SD configuration is
  documented by the [upstream research project](https://github.com/Andymas82/QianNiao-FH8616-Camera-Research/blob/main/docs/rtsp.md).
- The vendor cloud is enabled by default. Ozma setup must write
  `cloud_enable=no`, `cloud_qn=no`, and `cloud_zn=no` in that file.
- RTSP and ONVIF use factory credentials published by the research project.
  Ozma setup must replace them and must not ship them in code or defaults.
- Pan/tilt works through ONVIF `ContinuousMove` and `Stop`. Presets are
  inconsistent across tests.
- SSH key login and persistence across restart were demonstrated on both
  owner units after installing an owner-built Dropbear service. The exact
  package/build procedure is not yet reproducible from the public notes; do
  not treat this as a factory interface or guaranteed update channel. See
  [upstream research status](https://github.com/Andymas82/QianNiao-FH8616-Camera-Research#research-status)
  and [SSH notes](https://github.com/Andymas82/QianNiao-FH8616-Camera-Research/blob/main/docs/ssh.md).

## Behaviour to capture

Capture with a temporary tool staged by a separately verified research method and import with
[`ozma-device-import-trace`](../device-ir-trace-import.md). Each item needs
markers and repeated captures.

| Function | Vendor behaviour reported | Likely interface |
|---|---|---|
| Sensor bring-up and modes | GC2375 MIPI, sensor libraries for eight GalaxyCore parts | I²C to sensor, MIPI and ISP registers |
| ISP and H.264 encoder | Fullhan ISP, `venc_capa=h264` | Memory-mapped registers (no Device IR bus yet) |
| Pan/tilt motors | `ptz_type=pwm`, `pan_invert=1` | PWM and GPIO |
| IR-cut filter | `ircut_twice=1` | GPIO pulses |
| Day/night sensing | `ldr_region=[0,900,day],[600,-1,night]`, `nightday_latency=3000` | ADC (`/proc/driver/sadc`) |
| IR illumination | `smart_ir=yes` | GPIO or PWM |
| Audio | `ipc_audio=yes`, `rtsp_audio=yes` | Codec registers, I²S |
| Wi-Fi | `wpa_supplicant` on vendor Linux 4.9.129 | SDIO or USB radio, chip not identified |

## Blockers for a complete Ozma image

- No UART console, flash dump, or bootloader analysis has been published.
- No independent recovery path exists for internal flash, so `initial_flash`
  and `firmware_ota` stay blocked until one is documented and tested.
- Wi-Fi chip, flash layout, and memory size are unknown.
- The ISP and encoder are register-level blocks that Device IR cannot express
  yet. They need a reviewed SoC driver or a new bus kind, derived from traces
  and any public Fullhan documentation, not from vendor code.

## Device IR firmware provenance

The following is an initial evidence ledger. The `spi_clip` method is a
candidate to investigate, not a confirmed working recovery path; no dump,
flash geometry, safe voltage, or clip test is published. No complete Ozma
build or update transition is currently known.

```yaml
firmware:
  flash_methods:
    - id: vendor_sd_bootstrap
      kind: removable_media
      description: Vendor system reads its configuration from FAT32 microSD; use for research bootstrap only, not as the deployed Ozma runtime.
      access:
        - kind: physical
          actions: [open_case]
      identity: software_reported
      recovery: Power off and remove the SD card; this restores the vendor boot path only if no internal flash was written.
      references:
        - locator: https://github.com/Andymas82/QianNiao-FH8616-Camera-Research
          confidence: inferred
    - id: spi_clip
      kind: in_circuit_spi
      description: Candidate direct SPI flash read/write method; chip and wiring are not yet identified or tested.
      access:
        - kind: physical
          actions: [open_case, clip]
      identity: null
      recovery: Unknown; establish verified backup, voltage, pinout, and restore procedure before any write.
      references:
        - locator: https://github.com/Andymas82/QianNiao-FH8616-Camera-Research
          confidence: unknown
  builds:
    - id: vendor_20250721_1640
      version: 20250721.1640
      publisher: vendor
      security_notes: ["Observed running vendor Linux 4.9.129; image digest and signature status unknown."]
      writable_by: []
      update_methods: []
  transitions: []
```

The candidate media method is only for research capture and must not be
interpreted as a requirement for Ozma operation. Captured behaviour becomes
reviewed Device IR; a replacement image must not link or invoke OEM software.
As evidence grows, record distinct stock revisions and explicit transitions:
the ability to write one revision does not imply another revision is
flashable, and a vendor OTA route can be more secure than direct replacement
when its signature and downgrade properties are verified.
