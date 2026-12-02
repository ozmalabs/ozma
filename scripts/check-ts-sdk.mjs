#!/usr/bin/env node
// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//
// Cross-repo check: the generated @ozma/sdk ControlMessage oneof must match the
// runtime's documented control contract (field numbers 1-22,
// docs/protobuf-core-plan.md and ozma-protocol-proto).
//
// Prerequisites (the SDK is a submodule, so its dist is not committed):
//   npm --prefix sdk/typescript ci
//   npm --prefix sdk/typescript run build
//
// Run: node scripts/check-ts-sdk.mjs

import assert from "node:assert/strict";
import { access, readFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const sdkDir = path.resolve(here, "../sdk/typescript");

const pkg = JSON.parse(
  await readFile(path.join(sdkDir, "package.json"), "utf8"),
);
const entry = path.resolve(sdkDir, pkg.exports["."].import);

try {
  await access(entry);
} catch {
  console.error(`error: ${entry} is missing.`);
  console.error("Build the SDK submodule first:");
  console.error("  npm --prefix sdk/typescript ci");
  console.error("  npm --prefix sdk/typescript run build");
  process.exit(1);
}

const sdk = await import(pathToFileURL(entry).href);

// Keep this list aligned with control.proto's ControlMessage oneof and the
// runtime's documented 1-22 numbering.
const expected = [
  ["hello", 1],
  ["helloAck", 2],
  ["session", 3],
  ["error", 4],
  ["sceneCommit", 5],
  ["dataUpdate", 6],
  ["definitionPatch", 7],
  ["actionInvoke", 8],
  ["interactionEvent", 9],
  ["definition", 10],
  ["definitionRef", 11],
  ["input", 12],
  ["inputLatency", 13],
  ["inputLatencyAck", 14],
  ["event", 15],
  ["ping", 16],
  ["pong", 17],
  ["bye", 18],
  ["captureStart", 19],
  ["captureStop", 20],
  ["captureState", 21],
  ["keyframeRequest", 22],
];

assert.equal(sdk.ControlMessageSchema.typeName, "ozma.v1.ControlMessage");

const actual = sdk.ControlMessageSchema.fields.map((field) => {
  assert.ok(field.oneof, `${field.localName} is not a oneof member`);
  return [field.localName, field.number];
});

assert.deepEqual(
  actual,
  expected,
  "generated @ozma/sdk ControlMessage does not match the runtime's 1-22 contract",
);

console.log(
  `ok: @ozma/sdk ControlMessage has ${actual.length} oneof fields, numbers 1-22`,
);
