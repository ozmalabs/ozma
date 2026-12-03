# TypeScript SDK consumption and migration path

Status: `@ozma/sdk` v0.1.0-dev.8 is published from the MIT SDK repository and
mounted here as the `sdk/` submodule. Generated bindings are committed in the
SDK, so the runtime can consume them without running `buf`.

The canonical contract remains `sdk/spec/proto/ozma/v1/*.proto`. The TypeScript
package is generated from that commit; it is not a second source of truth.

## What exists now

- `sdk/typescript/` — `@ozma/sdk`, protobuf-es bindings for all 14 `ozma.v1`
  files, re-exported from the package root.
- `web/display/` — migrated. `protocol.ts` is the source for the browser
  Display codec and consumes the generated `DisplayDefinition`, `DataUpdate`,
  `FieldValue`, `ActionInvoke`, `PointerEvent`, `SemanticEvent`, and
  `InteractionEvent` types. `protocol.js` is the checked-in esbuild ESM bundle
  imported by the page; there are no hand-written protobuf message definitions
  in `web/display`.
- `scripts/check-ts-sdk.mjs` — cross-repo guard. It imports the built SDK
  package and asserts `ControlMessage` has exactly the runtime's documented
  oneof fields, numbers 1–22 (see `docs/protobuf-core-plan.md` §14).

Local checks:

```bash
npm --prefix sdk/typescript ci
npm --prefix sdk/typescript run build
node scripts/check-ts-sdk.mjs

npm --prefix web/display ci
npm --prefix web/display run build   # protocol.ts -> protocol.js
npm --prefix web/display run typecheck
npm --prefix web/display test
```

The SDK's own CI regenerates and fails on drift; `scripts/check-ts-sdk.mjs`
proves the pinned submodule still matches the runtime's control envelope. The
`display-platform.yml` node job builds the SDK first, then builds, type-checks,
and tests the browser adapter.

## Migration path

The browser Display protocol adapter is migrated. Remaining work is mobile and
the other web envelopes:

1. **Mobile REST DTOs (follow-up).** The mobile client's REST payload types are
   not protobuf messages. They need an OpenAPI-generated client or types from
   the controller's HTTP schema first; do not point them at `@ozma/sdk` proto
   types. Keep UI and domain models separate from wire DTOs.
2. **Mobile protobuf types (follow-up).** Where the mobile client consumes
   protobuf session/display messages, add
   `"@ozma/sdk": "file:../sdk/typescript"` to `mobile/package.json` and replace
   wire-shaped declarations in `mobile/src/api/types.ts` with generated types
   (`Hello`, `TransportCandidate`, `SessionEvent`, display/data messages).
   React Native needs the protobuf-es runtime and a `bigint` polyfill for
   64-bit fields.
3. **Session control envelopes (web, follow-up).** `web/display/client.js`
   still uses hand-written JSON registration and hello envelopes. Introduce the
   generated `ControlMessage` for encode/decode where the runtime has moved,
   and keep the existing WebCodecs/media path. `Hello`/`HelloAck` stay JSON
   until the runtime's JSON fallback is retired.
4. **Transport descriptors (both, follow-up).** Use `TransportCandidate`,
   `TurnRelay`, `TransportDescriptor` and `ChannelDescriptor` for candidate
   selection and TURN credentials instead of ad-hoc objects.
5. **Delete duplicates.** Only after a client path is exercised end-to-end:
   remove the superseded hand-written types, add a CI job that pins the SDK tag
   and runs `scripts/check-ts-sdk.mjs`, and keep the Rust contract crates as the
   runtime implementation.

Consumers outside this repository install the published package:

```bash
npm install @ozma/sdk @bufbuild/protobuf
```

Do not edit `sdk/` in place: change the proto in `ozmalabs/ozma-sdk`, tag it,
then bump the submodule here.
