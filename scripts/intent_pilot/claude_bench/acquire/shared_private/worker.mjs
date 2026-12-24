#!/usr/bin/env node
// Independent worker process for one shared/private memory trial.
// Loads the Node-API addon, maps the resource read-only, verifies its digest,
// holds private Rust and JS mutable state, and waits on stdin commands from
// the parent while the parent samples /proc/<pid>/smaps.

import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import path from "node:path";
import process from "node:process";

const require = createRequire(import.meta.url);
const MAGIC = Buffer.from("OZMA-RESOURCE-V1\n");

function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i].startsWith("--")) {
      out[argv[i].slice(2)] = argv[i + 1];
      i += 1;
    }
  }
  return out;
}

function send(message) {
  process.stdout.write(`${JSON.stringify(message)}\n`);
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  const addonPath = path.resolve(args.addon);
  const resourcePath = path.resolve(args.resource);
  const expected = args.expected;
  const owner = args.owner || "worker";
  const workerIndex = Number(args.index || 0);
  const addon = require(addonPath);

  const loadStart = process.hrtime.bigint();
  const resource = addon.openResource(resourcePath, expected);
  const info = addon.resourceInfo(resource);
  const verify = addon.resourceVerify(resource);
  const openMs = Number(process.hrtime.bigint() - loadStart) / 1e6;
  const view = addon.resourceBorrow(resource, 0, MAGIC.length);
  const read = addon.resourceRead(resource, 0, MAGIC.length);
  const magicOk = Buffer.from(view).equals(MAGIC) && Buffer.from(read).equals(MAGIC);
  const sampleView = addon.resourceBorrow(resource, 4096, 4096);
  const sampleRead = addon.resourceRead(resource, 4096, 4096);
  const viewMatchesRead = Buffer.from(sampleView).equals(Buffer.from(sampleRead));
  const viewFingerprint = createHash("sha256").update(sampleView).digest("hex");

  // Private mutable Rust session objects (no globals in the addon).
  const session = addon.sessionCreate(`${owner}-main`);
  const guard = addon.sessionCreate(`${owner}-guard`);
  const freshSession = addon.sessionSnapshot(session);
  const freshGuard = addon.sessionSnapshot(guard);
  addon.sessionBump(session, 3);
  addon.sessionSetMarker(session, 100 + workerIndex);
  addon.sessionBump(session, 2);
  const mutated = addon.sessionSnapshot(session);
  const guardAfterMutation = addon.sessionSnapshot(guard);
  addon.sessionBump(guard, 7);
  const reset = addon.sessionReset(session);
  const guardAfterReset = addon.sessionSnapshot(guard);
  addon.sessionBump(session, 5);
  const afterResetBump = addon.sessionSnapshot(session);

  // Private mutable JS state owned by this process and this worker object.
  const jsState = {
    owner,
    sessionId: `${owner}-js`,
    counter: 0,
    marker: 0,
    history: [],
  };
  jsState.counter += 3;
  jsState.marker = 100 + workerIndex;
  jsState.history.push(3);
  jsState.counter += 2;
  jsState.history.push(5);

  const isolationOk =
    freshSession.counter === 0 &&
    freshSession.marker === 0 &&
    freshSession.mutations === 0 &&
    freshGuard.counter === 0 &&
    freshGuard.mutations === 0 &&
    mutated.counter === 5 &&
    mutated.marker === 100 + workerIndex &&
    mutated.mutations === 3 &&
    guardAfterMutation.counter === 0 &&
    guardAfterMutation.mutations === 0 &&
    reset.counter === 0 &&
    reset.marker === 0 &&
    reset.mutations === 0 &&
    guardAfterReset.counter === 7 &&
    guardAfterReset.mutations === 1 &&
    afterResetBump.counter === 5 &&
    afterResetBump.mutations === 1 &&
    jsState.counter === 5 &&
    jsState.marker === 100 + workerIndex;

  let rechecks = 0;
  let closed = false;

  send({
    type: "ready",
    pid: process.pid,
    runtime: process.versions.bun ? "bun" : "node",
    owner,
    worker_index: workerIndex,
    open_ms: openMs,
    info,
    verify_ok: verify.ok === true && verify.checksum === expected,
    magic_ok: magicOk,
    view_matches_read: viewMatchesRead,
    view_fingerprint: viewFingerprint,
    fresh_session: freshSession,
    fresh_guard: freshGuard,
    mutated,
    guard_after_mutation: guardAfterMutation,
    reset,
    guard_after_reset: guardAfterReset,
    after_reset_bump: afterResetBump,
    js_state: { ...jsState, history: [...jsState.history] },
    isolation_ok: isolationOk,
  });

  let buffer = "";
  process.stdin.setEncoding("utf8");
  process.stdin.on("data", (chunk) => {
    buffer += chunk;
    let newline = buffer.indexOf("\n");
    while (newline >= 0) {
      const line = buffer.slice(0, newline).trim();
      buffer = buffer.slice(newline + 1);
      if (line === "recheck") {
        rechecks += 1;
        const again = addon.resourceVerify(resource);
        addon.sessionBump(session, 1);
        jsState.counter += 1;
        jsState.history.push(jsState.counter);
        const snap = addon.sessionSnapshot(session);
        const guardSnap = addon.sessionSnapshot(guard);
        const view2 = addon.resourceBorrow(resource, 4096, 4096);
        const read2 = addon.resourceRead(resource, 4096, 4096);
        send({
          type: "recheck",
          pid: process.pid,
          rechecks,
          verify_ok: again.ok === true && again.checksum === expected,
          view_matches_read: Buffer.from(view2).equals(Buffer.from(read2)),
          snapshot: snap,
          guard_snapshot: guardSnap,
          js_state: { ...jsState, history: [...jsState.history] },
          isolation_ok: guardSnap.counter === 7 && snap.counter === 6,
        });
      } else if (line === "exit") {
        addon.resourceClose(resource);
        addon.sessionClose(session);
        addon.sessionClose(guard);
        closed = true;
        const finalSnap = addon.sessionSnapshot(session);
        const finalGuard = addon.sessionSnapshot(guard);
        send({
          type: "exit",
          pid: process.pid,
          rechecks,
          closed,
          resource_closed: addon.resourceInfo(resource).closed,
          session_closed: finalSnap.closed === true && finalSnap.counter === 6,
          guard_closed: finalGuard.closed === true && finalGuard.counter === 7,
          js_state: { ...jsState, history: [...jsState.history] },
        });
        process.exit(0);
      } else if (line === "snapshot") {
        send({
          type: "snapshot",
          pid: process.pid,
          snapshot: addon.sessionSnapshot(session),
          guard_snapshot: addon.sessionSnapshot(guard),
          js_state: { ...jsState, history: [...jsState.history] },
        });
      }
      newline = buffer.indexOf("\n");
    }
  });
  process.stdin.on("end", () => {
    if (!closed) process.exit(0);
  });
}

try {
  main();
} catch (error) {
  send({
    type: "error",
    pid: process.pid,
    error: String(error && error.stack ? error.stack : error),
  });
  process.exitCode = 1;
}
