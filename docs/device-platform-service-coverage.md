# Device platform and service coverage

Phase 4D inventory for the Device IR / ESPHome execution plan. This maps each
capability area to exact ESPHome matrix IDs, the Ozma implementation seam,
current target evidence, and its limit. “Available” means a code or documented
path exists in this checkout; it does not imply target qualification or
production readiness.

The [compatibility matrix](esphome-compatibility-matrix.json) is pinned to
ESPHome 2026.11.2. Its `target`, `adapter_target`, `tested_options`, and
`evidence` fields are authoritative for each listed item. The IDs below are
exact values of matrix `items[].id`; they are pointers into that inventory,
not claims that Ozma implements or supports those ESPHome components.

## Coverage matrix

| Capability | ESPHome matrix entries | Ozma implementation location | Target status | Coverage limit / next evidence |
| --- | --- | --- | --- | --- |
| MCU and board support | `esp32`, `rp2040_pwm` (representative platform entries) | `ozma-node/src/serial_programmer.rs`; `ozma-firmware-core/`; `docs/device-ir-build-plan.md` | Matrix target is `not qualified`; paired build/program selection has mock evidence. ESP32 ROM is the only concrete programmer. | No real MCU builder, MCU HAL, or Device IR MCU runtime is established. STM32 is a nominated pilot family, but no board/revision or programmer has been qualified. Record exact board, HAL, toolchain, image, and programmer evidence per combination. |
| Provisioning and recovery | `provisioning`, `improv_base`, `improv_ble`, `improv_serial`, `ota`, `safe_mode`, `factory_reset` | `docs/device-update-contract-v1.md`; `ozma-node/src/serial_programmer.rs`; `ozma-node/src/firmware_ota.rs`; `ozma-node/src/device_ir_lifecycle.rs` | Software contracts and mock state machines only. `improv_ble` declares an ESP32 BLE server backend in source, but this is not qualification evidence. | No real ESPHome provisioning flow or target-specific Ozma builder/writer is integrated. Qualify initial flash, recovery, OTA, and enrollment separately for each named target. |
| Deep sleep and power lifecycle | `deep_sleep`, `esp32_power_management` | `ozma-node/src/device_ir_power.rs`; `docs/device-ir-build-plan.md` | ESPHome source entries only; target not qualified. No Ozma MCU lifecycle target is qualified. | No Device IR sleep scheduler or wake-source contract is established. Define wake sources, retained state, and unavailable interval for each target and bench-test wake behavior. |
| BLE | `bluetooth_proxy`, `esp32_ble`, `esp32_ble_client`, `esp32_ble_tracker`, `rp2040_ble`, `xiaomi_ble`, `zephyr_ble_server` | `controller/esphome_bridge.py` and `controller/esphome_bridge_api.py` provide the ESPHome Native API bridge; no native Device IR BLE transport is established. | Listed matrix items have `target: not qualified`; no two-family BLE bench result is recorded. | Bridge coverage depends on the deployed ESPHome firmware and its exact BLE component/device. Add the component ID, firmware target, device, and Native API trace for each supported combination. |
| Networking | `network`, `wifi`, `ethernet`, `mdns`, `api`, `mqtt`, `web_server`, `web_server_idf` | ESPHome Native API client: `controller/esphome_bridge.py`; controller routes: `controller/esphome_bridge_api.py` and `controller/api.py`. Device IR build interfaces are in `ozma-node/src/serial_programmer.rs`. | ESPHome matrix items have `target: not qualified`; controller bridge is protocol-test covered, with no target/network hardware qualification. | Device IR does not provision Wi-Fi/Ethernet. Do not claim a network stack from a controller-side bridge. Record firmware, interface, credentials mode, and reconnect evidence per target. |
| Home Assistant integration | `api`, `mqtt`, `mqtt_subscribe`, `homeassistant` | `controller/esphome_bridge.py`, `controller/esphome_bridge_api.py`, `controller/api.py`, `controller/tests/test_esphome_bridge.py` | Software tests cover enrollment, entity discovery/state/reconnect, and scoped actions. No live Home Assistant or hardware acceptance is recorded. | Native API entity grants are not configured for deployment. MQTT is a separate adapter and is not implemented by the bridge. Record actual device families, firmware, credentials, and entity behavior before advertising integration support. |
| Automation | `homeassistant`, `interval`, `script` | `docs/device-ir-build-plan.md` defines Device IR as bounded peripheral behavior; controller bridge implements scoped entity actions, not an automation engine. | ESPHome source entries only; no Ozma automation target is qualified. | No native automation engine is mapped by this phase. Identify whether logic runs on device firmware or host, then test offline behavior, ordering, resource bounds, and safety constraints. |
| Display | `display`, `mipi_spi`, `mipi_rgb`, `epaper_spi`, `ssd1306_i2c`, `ssd1306_spi`, `ssd1322_spi`, `max7219` | Ozma display service: `docs/display-device-adapters.md`, `docs/display-platform/README.md`; protocol definitions are in the display platform docs. | Matrix targets remain `not qualified`; Ozma display adapters are a separate product surface with their own adapter-specific support. | This is not Device IR display coverage. Check the display adapter guide and its acceptance evidence for each exact host/backend. The IDs above are representative matrix entries; other display entries remain individually scoped in the matrix. |
| Media | `camera`, `camera_encoder`, `esp32_camera`, `i2s_audio`, `media_player`, `speaker` | `docs/phase4-v4l2-media-report.md` and related media reports; host capture/encode/playback paths are backend-specific. | Host reports only qualify the exact hardware and backend named there; ESPHome matrix targets are not qualified. | Media features are not MCU or Device IR capabilities by default. Keep codec, driver, and hardware evidence attached to the exact backend and model. |
| Vendor algorithms | `bme680_bsec`, `bme68x_bsec2`, `bme68x_bsec2_i2c` | ESPHome matrix source records the upstream integrations; Ozma device definitions and bus implementations are under `ozma-device-ir/` and `ozma-node/`. | Matrix target is `not qualified`; no general Ozma vendor-algorithm implementation is established. | Review the specific library license, supported target, version, and computed outputs. Raw register access or an imported definition does not establish algorithm support. |
| Sensor and peripheral behavior | Representative exact IDs: `bme280_i2c`, `bme280_spi`, `mcp23008`, `mcp23017`, `pmsa003i`, `scd4x` | Definitions and acceptance evidence: `examples/device/`, `ozma-device-ir/`, `ozma-node/`; see the linked per-device acceptance reports in the [execution status](device-ir-esphome-execution-status.md). | Evidence is per definition, bus binding, mode, and target. The ESPHome entries remain unqualified unless their matrix row records stronger evidence. | Do not generalize a definition or report to a different bus, adapter, variant, or MCU. Record schema, transaction/transcript, simulation, and hardware evidence as separate tiers. |

## Claim rules

1. Every public platform claim names the firmware/runtime/host service, exact
   target, and supported mode. Leave the target unqualified until evidence is
   recorded against that exact combination.
2. For ESPHome, cite the exact matrix item ID and its evidence fields. An
   upstream component or source-role review is not proof Ozma integrates it.
3. For Device IR, cite the specific definition, binding, transaction tests,
   and hardware report. A schema or import alone does not prove executable
   behavior.
4. Vendor code needs license review and an explicit list of outputs the
   implementation computes. Do not claim an algorithm from raw register
   access.
5. Hardware evidence is required for timing, radio behavior, boot/update, or
   electrical claims. Simulators and transcript tests remain separate evidence
   tiers.

## Current release disposition

This inventory is a routing map, not an acceptance record. The available
evidence supports describing Device IR as a bounded peripheral-definition and
runtime path with individually documented device coverage, and ESPHome as a
partially implemented Native API bridge with tested entity observations and
scoped actions. It does not support blanket claims for MCU boards, BLE, deep
sleep, provisioning, automation, or vendor libraries. Real two-family device
and deployment integration gates remain open.
