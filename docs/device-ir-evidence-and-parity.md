# Device IR resource and RGB compatibility evidence

This note records what the repository currently demonstrates, not vendor
certification. A parser, protocol encoder, generated fixture, or mocked bus test
is not evidence that a physical device or third-party application's private
configuration format works.

## Device IR artifacts and resource grants

External compiled artifacts are loaded and validated by
`ozma_node::device_registry::load_artifact_file` before selection in
`ozma-node/src/main.rs`. The signed-artifact policy and its unsigned-development
mode are described in [artifact signing](device-ir-artifact-signing.md). In
particular, the embedded build-time catalog is treated as a trusted build
input; it is not the same trust boundary as an operator-supplied artifact.

Artifacts declare logical buses, but do not grant access to physical resources.
The node requires explicit logical-to-physical mappings and backend-specific
allowlists. Device IR control routes are bearer-guarded and body-limited; I²C,
SPI, UART, and IIO mappings are checked before runtime initialization. The
control contract and representative commands are in
[device-ir-control.md](device-ir-control.md). The IIO control acceptance tests
use temporary fake sysfs channels and exact allowlist checks
([acceptance note](device-ir-iio-control-acceptance.md)); they do not establish
that a physical ADC is present or electrically correct. Access remains bounded
by the pre-existing bus/service controls; an artifact alone is not a grant.

## RGB compatibility evidence (repository snapshot)

| Target | Demonstrated here | Not demonstrated / compatibility intent |
|---|---|---|
| SignalRGB | `controller/display_importers/signalrgb.py` accepts a repository-defined JSON layout shape (`canvas`, `devices`, `effect`) and HTML metadata/shader themes. It preserves raw source and unknown JSON fields, extracts declared metadata and shader-tagged script text, and never executes JavaScript (`script_executed: False`). `tests/unit/controller/test_display_importers_extended.py::test_signalrgb_json_layout_and_html_theme_import` and the API test use authored synthetic payloads. | No provenance-backed real SignalRGB export fixture is present in the repository. These tests show behavior on the synthetic contract only; they do not establish native SignalRGB config compatibility or execute/translate arbitrary effects. Obtain and license representative real files before making that claim. |
| OpenRGB | `ozma-node/src/rgb_graph.rs` defines OpenRGB SDK TCP framing and packet builders; `display_transport_engine.rs` contains an OpenRGB TCP client path. | No representative OpenRGB device/profile file or interoperability evidence found in the checked-in tests. Packet construction is not a successful SDK session or device control claim. |
| WLED | `controller/display_importers/wled.py` recognizes configuration, preset/state, and LED-map JSON shapes and maps them into retained source plus normalized data. The node has WLED DRGB encoders and JSON compatibility code (`wled_compat.rs`); unit tests cover software behavior. | No physical WLED controller/strip result is established by the importer or packet unit tests. Firmware-version/device interoperability and electrical output remain unverified. |
| xLights | No xLights importer, representative fixture, or integration test found in the repository search. | No import/export or protocol parity claim. A format adapter and real, provenance-recorded sample are needed. |
| LedFx | No LedFx importer, representative fixture, or integration test found in the repository search. | No import/export or runtime parity claim. A format adapter and real, provenance-recorded sample are needed. |

## Q3 Max evidence boundary

`ozma-node/src/keyboard_firmware.rs` contains a software model named
`Keychron Q3 Max (TKL Tri-Mode Mesh Node)` and a documented diffusion-model
footprint. `ozma-node/src/display_driver_ir.rs` contains a generated display
driver IR example with a matching product name. These are repository-authored
models/examples, not manufacturer evidence, captured hardware measurements, or
proof of a native Q3 Max connection. No manufacturer claim is made here. The
actual keyboard/firmware/protocol compatibility and physical RGB topology remain
open until supported by cited primary material and reproducible hardware
measurements.

## Follow-up evidence required

For a physical qualification, record exact hardware/revision, host OS/kernel,
firmware/application version, wiring and power details, artifact digest, grant
configuration, test command, raw observations, and pass/fail criteria. Keep
real third-party configuration samples with provenance and redistribution
permission; until then, label importer examples synthetic. Do not elevate a
software fixture or protocol encoder test to a hardware-parity status.
