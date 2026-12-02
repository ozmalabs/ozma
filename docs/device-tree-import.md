# Device Tree Source partial importer

`ozma-device-import-devicetree` reads a bounded Device Tree Source (`.dts`)
file and emits an `ozma-device-partial-import` JSON report. The report is
deliberately not a `DeviceSpec`, and its `completeness.executable` value is
always `false`.

```sh
cargo run -p ozma-device-ir --bin ozma-device-import-devicetree -- \
  board.dts --output board.partial.json
```

The importer records node paths and labels, compatible strings, inherited
address/size cell decoding for `reg`, parent/child hierarchy, phandle
references, and GPIO, interrupt, and supply properties when their source
syntax is recognizable. It retains unrecognized properties as source-like
metadata for review.

It does not preprocess `/include/` files or C macros, resolve binding-specific
cell meanings, select or authorize a physical bus, or infer protocol
transactions, timing, retries, calibration, power sequencing, interrupt
handling, or an output schema. Those entries are explicitly listed in
`semantic_loss` and `completeness.required_for_execution`; the complete,
preprocessed tree and the relevant binding/device documentation must be
reviewed before any executable device program is authored.
