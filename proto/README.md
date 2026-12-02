# Ozma protocol proto schema

`proto/` is the source of truth for the Ozma session protocol. Rust bindings
are generated at build time by the `ozma-protocol-proto` crate; other language
bindings are generated from the same files.

## Layout

```text
proto/ozma/v1/
  version.proto      # ProtocolVersion, WireFormat
  ids.proto          # NodeId, SessionId, ClientId, TrackId, DisplayId
  error.proto        # ApiError, ErrorCode
  capability.proto   # NodeCapabilities and media/format types
  transport.proto    # TransportMode, channels, TransportInfo, SessionOffer
  session.proto      # Session, SessionSpec, consent, SessionEvent
  display.proto      # DisplayMethod, capabilities, virtual displays, DisplayEvent
  scene.proto        # SceneSnapshot, SceneCommit, SceneNode, SceneOp
  data.proto         # DisplayDefinition, FieldDef, DataUpdate, FieldValue
  action.proto       # ActionDef, ActionInvoke, InteractionEvent
  input.proto        # InputEvent, latency probes, KeyframeRequest
  aperture.proto     # Aperture policy frames, proposals, receipts
  diagnostics.proto  # DiagnosticReport, RuntimeMetrics
  control.proto      # Hello, HelloAck, ControlMessage and control envelopes
```

All files use `package ozma.v1` and proto3.

## Conventions

- Field and enum numbers are part of the wire contract. Never reuse a number
  after removing a field or value; reserve it instead.
- Use `snake_case` for fields and `UPPER_SNAKE_CASE` for enum values. The zero
  enum value is always `*_UNSPECIFIED`.
- Use `optional` when field presence is meaningful (for example negotiated
  values and nullable scene structure).
- Use `oneof` for polymorphic content: scene node content, scene operations,
  field values, input events, and the control envelope.
- JSON is carried as `bytes` only for display definitions, definition patches
  and structured error details. Steady-state scene, data, action and control
  traffic is protobuf.
- New channel kinds are appended after existing values so channel identifiers
  do not shift.
- `Hello` and `HelloAck` are always JSON; `HelloAck.wire_format` selects the
  encoding for every later control message.
- File moves are allowed when the fully-qualified message name is unchanged;
  `buf breaking` runs with `WIRE_JSON`.

## Related crates

- `ozma-protocol-proto` — generated prost and pbjson bindings, plus the embedded
  `FileDescriptorSet`.
- `ozma-protocol` — hand-written domain types and the legacy JSON control
  model. These are converted to and from the generated types.
