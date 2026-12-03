# TypeScript SDK consumption and migration path

Status: `@ozma/sdk` v0.1.0-dev.8 is published from the MIT SDK repository and
mounted here as the `sdk/` submodule. Generated bindings are committed in the
SDK, so the runtime can consume them without running `buf`.

The canonical contract remains `sdk/spec/proto/ozma/v1/*.proto`. The TypeScript
package is generated from that commit; it is not a second source of truth.

## What exists now

- `sdk/typescript/` — `@ozma/sdk`, protobuf-es bindings for all 14 `ozma.v1`
  files, re-exported from the package root.
- `scripts/check-ts-sdk.mjs` — cross-repo guard. It imports the built SDK
  package and asserts `ControlMessage` has exactly the runtime's documented
  oneof fields, numbers 1–22 (see `docs/protobuf-core-plan.md` §14).

Local check:

```bash
npm --prefix sdk/typescript ci
npm --prefix sdk/typescript run build
node scripts/check-ts-sdk.mjs
```

The SDK's own CI regenerates and fails on drift; this script proves the pinned
submodule still matches the runtime's control envelope.

## Migration path

No web or mobile code is migrated in this slice. The intended order is:

1. **Contract types first (mobile).** Add `"@ozma/sdk": "file:../sdk/typescript"`
   to `mobile/package.json` and replace wire-shaped declarations in
   `mobile/src/api/types.ts` with generated types (`Hello`, `TransportCandidate`,
   `SessionEvent`, display/data messages). Keep UI and domain models; only
   protocol types move. React Native needs the protobuf-es runtime and a
   `bigint` polyfill for 64-bit fields.
2. **Session control (web).** `web/display/protocol.js` and `client.js` use
   hand-written JSON envelopes. Introduce the generated `ControlMessage` for
   encode/decode and keep the existing WebCodecs/media path. `Hello`/`HelloAck`
   stay JSON until the runtime's JSON fallback is retired.
3. **Transport descriptors (both).** Use `TransportCandidate`, `TurnRelay`,
   `TransportDescriptor` and `ChannelDescriptor` for candidate selection and
   TURN credentials instead of ad-hoc objects.
4. **Delete duplicates.** Only after a client path is exercised end-to-end:
   remove the superseded hand-written types, add a CI job that pins the SDK tag
   and runs `scripts/check-ts-sdk.mjs`, and keep the Rust contract crates as the
   runtime implementation.

Consumers outside this repository install the published package:

```bash
npm install @ozma/sdk @bufbuild/protobuf
```

Do not edit `sdk/` in place: change the proto in `ozmalabs/ozma-sdk`, tag it,
then bump the submodule here.
