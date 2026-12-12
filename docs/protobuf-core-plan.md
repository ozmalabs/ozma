# Protobuf-core protocol and display-method implementation plan

The original plan is preserved in the [plan archive](archive/plans/protobuf-core-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## R1–R2, N1, P1 — Test the negotiated wire boundary

Capture the same synthetic Hello, Setup and display-delta exchange through the
legacy JSON and negotiated Protobuf clients. Normalize semantic fields while
preserving presence, unknown values and revision information. Reuse the corpus
across node, controller and browser bindings.

Exercise both upgrade directions, absent fields, future enum values and
unsupported encodings. Verify explicit negotiation failure and unchanged grants.
Report encoded bytes, allocations and p95 decode cost per message before expanding
the binary path.
