# SignalRGB importer evidence

No authentic SignalRGB layout or theme export is included in this repository's
local fixtures, and this task did not identify a publicly available sample
export with verifiable provenance and redistribution terms. Consequently, the
SignalRGB examples in `test_display_importers_extended.py` are synthetic
contract tests only; they verify the importer behavior for those specific
constructed shapes, not compatibility with SignalRGB-generated files.

The importer in `controller/display_importers/signalrgb.py` accepts a
JSON-shaped layout with a `canvas` object and `devices` list (or a
SignalRGB-marked JSON object), and HTML-shaped theme metadata. These are
implementation-recognized shapes, not a claim that SignalRGB's product
exports files in those formats. No example fixture has been fabricated or
attributed to SignalRGB.

To make a compatibility claim, add a representative real file only after
recording its exact source URL or capture context, revision/date, license, and
any applicable redistribution constraints.
