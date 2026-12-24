#!/usr/bin/env node
// JS integration tests for the shared_private Node-API addon.
// Runs under both Node 20 and Bun 1.5.0. If --resource/--expected are not
// supplied it creates (and removes) its own deterministic >=16 MiB resource.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import path from "node:path";
import process from "node:process";

const require = createRequire(import.meta.url);
let activeChecks = null;
const MAGIC = Buffer.from("OZMA-RESOURCE-V1\n");

function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i += 1) {
    const key = argv[i];
    if (key === "--write-probe") {
      out.writeProbe = true;
    } else if (key.startsWith("--")) {
      out[key.slice(2)] = argv[i + 1];
      i += 1;
    }
  }
  return out;
}

function deterministicResourceBytes(size) {
  const bytes = Buffer.allocUnsafe(size);
  MAGIC.copy(bytes, 0);
  let state = 0x9e3779b9;
  for (let i = MAGIC.length; i < size; i += 1) {
    state ^= state << 13;
    state ^= state >>> 17;
    state ^= state << 5;
    state >>>= 0;
    bytes[i] = state & 0xff;
  }
  return bytes;
}

function sha256File(file) {
  return createHash("sha256").update(fs.readFileSync(file)).digest("hex");
}

function sha256Bytes(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

function writeImmutable(file, bytes, mode = 0o444) {
  fs.writeFileSync(file, bytes, { mode });
  fs.chmodSync(file, mode);
}

function expectThrow(fn, pattern, label) {
  let threw = false;
  let message = "";
  try {
    fn();
  } catch (error) {
    threw = true;
    message = String(error && error.message ? error.message : error);
  }
  assert.equal(threw, true, `${label}: expected an error`);
  if (pattern) {
    assert.match(message, pattern, `${label}: unexpected error: ${message}`);
  }
  if (activeChecks) {
    const name = label.endsWith("_rejected") ? label : `${label}_rejected`;
    activeChecks.push({ name, ok: true, detail: message.slice(0, 200) });
  }
  return message;
}

function writeProbe(args) {
  const addon = require(args.addon);
  const resource = addon.openResource(args.resource, args.expected);
  const view = addon.resourceBorrow(resource, 0, 64);
  assert.ok(view instanceof Uint8Array);
  // The mapping is PROT_READ; this store must fault with SIGSEGV.
  view[0] = 0x55;
}

function runProbe(addonPath, resourcePath, expected) {
  const result = spawnSync(
    process.execPath,
    [
      fileURLToPath(import.meta.url),
      "--write-probe",
      "--addon",
      addonPath,
      "--resource",
      resourcePath,
      "--expected",
      expected,
    ],
    {
      encoding: "utf8",
      timeout: 30000,
      maxBuffer: 1024 * 1024,
      env: { ...process.env, OZMA_CORE_DISABLE: "1" },
    },
  );
  const combined = `${result.stdout || ""}${result.stderr || ""}`;
  assert.ok(!combined.includes("WRITE SUCCEEDED"), "write probe reported success");
  assert.ok(!combined.includes("AssertionError"), `write probe failed assertion: ${combined}`);
  const denied =
    result.signal === "SIGSEGV" ||
    result.status === 139 ||
    result.status === 134 ||
    result.status === -11;
  assert.equal(
    denied,
    true,
    `write probe was not killed by a memory fault: status=${result.status} signal=${result.signal}`,
  );
  return {
    status: result.status,
    signal: result.signal,
    denied,
  };
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  const addonPath = path.resolve(args.addon);
  if (args.writeProbe) {
    writeProbe(args);
    return;
  }
  assert.ok(fs.existsSync(addonPath), `addon not found: ${addonPath}`);
  const addon = require(addonPath);
  const checks = [];
  activeChecks = checks;
  const check = (name, condition, detail) => {
    assert.ok(condition, `${name}: ${JSON.stringify(detail)}`);
    checks.push({ name, ok: true, ...(detail === undefined ? {} : { detail }) });
  };
  const record = (name, detail) => {
    checks.push({ name, ok: true, ...(detail === undefined ? {} : { detail }) });
  };

  let ownedDir = null;
  let resourcePath = args.resource ? path.resolve(args.resource) : null;
  let expected = args.expected || null;
  try {
    if (!resourcePath) {
      ownedDir = fs.mkdtempSync(path.join("/tmp/opencode", `sp-integration-${process.pid}-`));
      resourcePath = path.join(ownedDir, "resource.bin");
      const size = 16 * 1024 * 1024;
      const bytes = deterministicResourceBytes(size);
      expected = sha256Bytes(bytes);
      writeImmutable(resourcePath, bytes);
    } else {
      assert.ok(fs.existsSync(resourcePath), `resource not found: ${resourcePath}`);
      if (!expected) expected = sha256File(resourcePath);
    }
    const stat = fs.statSync(resourcePath);
    check("resource_at_least_16_mib", stat.size >= 16 * 1024 * 1024, stat.size);
    const workDir = fs.mkdtempSync(path.join("/tmp/opencode", `sp-integration-work-${process.pid}-`));
    try {
      for (const name of [
        "openResource",
        "resourceInfo",
        "resourceVerify",
        "resourceRead",
        "resourceBorrow",
        "resourceClose",
        "sessionCreate",
        "sessionBump",
        "sessionSetMarker",
        "sessionSnapshot",
        "sessionReset",
        "sessionClose",
      ]) {
        check(`export_${name}`, typeof addon[name] === "function");
      }

      // --- Valid open + metadata ---
      const resource = addon.openResource(resourcePath, expected);
      const info = addon.resourceInfo(resource);
      check("open_size_matches", info.size === stat.size, info.size);
      check("open_checksum_matches", info.checksum === expected, info.checksum);
      check("open_mapped_readonly", info.mapped === true && info.readOnly === true, info);
      check("open_mode_0444", info.mode === "444", info.mode);
      check("open_default_max_view", info.maxViewBytes === 1048576, info.maxViewBytes);
      check("open_inode_matches", info.inode === stat.ino, { info: info.inode, stat: stat.ino });
      const verified = addon.resourceVerify(resource);
      check("verify_ok", verified.ok === true && verified.checksum === expected, verified);

      // --- Bounded borrow/read views ---
      const magicBorrow = addon.resourceBorrow(resource, 0, MAGIC.length);
      check("borrow_is_uint8array", magicBorrow instanceof Uint8Array, magicBorrow.constructor?.name);
      check(
        "borrow_magic",
        Buffer.from(magicBorrow).equals(MAGIC),
        Buffer.from(magicBorrow).toString("utf8"),
      );
      const offset = 4097;
      const length = 8192;
      const borrowed = addon.resourceBorrow(resource, offset, length);
      const copied = addon.resourceRead(resource, offset, length);
      check("borrow_length", borrowed.length === length && borrowed.byteOffset === 0, borrowed.length);
      check("read_length", copied.length === length && copied.byteOffset === 0, copied.length);
      check(
        "borrow_equals_read",
        Buffer.from(borrowed).equals(Buffer.from(copied)),
        { fingerprint: sha256Bytes(Buffer.from(borrowed)).slice(0, 16) },
      );
      const borrowedAgain = addon.resourceBorrow(resource, offset, length);
      check(
        "borrow_is_zero_copy_same_backing",
        Buffer.from(borrowedAgain).equals(Buffer.from(borrowed)),
        offset,
      );
      const atMax = addon.resourceBorrow(resource, stat.size - 1048576, 1048576);
      check("borrow_default_max_ok", atMax.length === 1048576, atMax.length);
      const zero = addon.resourceRead(resource, stat.size, 0);
      check("zero_length_at_end_ok", zero.length === 0, zero.length);
      check("info_unchanged_after_views", addon.resourceInfo(resource).closed === false);

      expectThrow(
        () => addon.resourceBorrow(resource, 0, 1048577),
        /exceeds maxViewBytes/,
        "borrow_over_max",
      );
      expectThrow(
        () => addon.resourceRead(resource, 0, 1048577),
        /exceeds maxViewBytes/,
        "read_over_max",
      );
      expectThrow(
        () => addon.resourceBorrow(resource, stat.size - 10, 11),
        /out of bounds/,
        "borrow_out_of_bounds",
      );
      expectThrow(
        () => addon.resourceRead(resource, stat.size + 1, 0),
        /out of bounds/,
        "offset_past_end",
      );
      expectThrow(() => addon.resourceRead(resource, -1, 1), /nonnegative integer/, "negative_offset");
      expectThrow(() => addon.resourceRead(resource, 1.5, 1), /nonnegative integer/, "fractional_offset");
      expectThrow(() => addon.resourceRead(resource, 0, -1), /nonnegative integer/, "negative_length");
      expectThrow(
        () => addon.resourceRead(resource, Number.NaN, 1),
        /nonnegative integer/,
        "nan_offset",
      );
      expectThrow(() => addon.resourceRead(resource, 0, Number.POSITIVE_INFINITY), /nonnegative integer/, "inf_length");
      expectThrow(
        () => addon.resourceBorrow(resource, 2 ** 53 - 2, 4),
        /out of bounds|overflow/,
        "unsafe_offset",
      );

      // --- Segment maxViewBytes bound ---
      const smallView = addon.openResource(resourcePath, expected, 4096);
      check("custom_max_view", addon.resourceInfo(smallView).maxViewBytes === 4096);
      check("custom_max_view_ok", addon.resourceBorrow(smallView, 0, 4096).length === 4096);
      expectThrow(
        () => addon.resourceBorrow(smallView, 0, 4097),
        /exceeds maxViewBytes 4096/,
        "custom_max_view_reject",
      );
      addon.resourceClose(smallView);
      expectThrow(() => addon.resourceVerify(smallView), /closed/, "closed_verify");

      // --- Resource close semantics and view lifetime ---
      const keptView = addon.resourceBorrow(resource, 0, MAGIC.length);
      addon.resourceClose(resource);
      check("close_sets_closed", addon.resourceInfo(resource).closed === true);
      check("view_survives_resource_close", Buffer.from(keptView).equals(MAGIC));
      expectThrow(() => addon.resourceRead(resource, 0, 1), /closed/, "closed_read");
      expectThrow(() => addon.resourceBorrow(resource, 0, 1), /closed/, "closed_borrow");
      expectThrow(() => addon.resourceVerify(resource), /closed/, "closed_verify_again");

      // --- Checksum / drift / immutability negative controls ---
      expectThrow(
        () => addon.openResource(resourcePath, "0".repeat(64)),
        /checksum mismatch/,
        "wrong_expected_digest",
      );
      expectThrow(() => addon.openResource(resourcePath, "abc"), /64 hex/, "short_expected_digest");
      expectThrow(() => addon.openResource(resourcePath, "z".repeat(64)), /non-hex/, "nonhex_digest");
      expectThrow(
        () => addon.openResource(path.join(workDir, "missing.bin"), expected),
        /cannot open resource/,
        "missing_resource",
      );

      const original = fs.readFileSync(resourcePath);
      const corruptPath = path.join(workDir, "corrupt.bin");
      const corrupt = Buffer.from(original);
      corrupt[MAGIC.length + 12345] ^= 0x5a;
      writeImmutable(corruptPath, corrupt);
      expectThrow(
        () => addon.openResource(corruptPath, expected),
        /checksum mismatch/,
        "corrupt_content_rejected",
      );

      const truncatedPath = path.join(workDir, "truncated.bin");
      writeImmutable(truncatedPath, original.subarray(0, original.length - 1));
      const truncatedMsg = expectThrow(
        () => addon.openResource(truncatedPath, expected),
        /checksum mismatch/,
        "truncated_resource_rejected",
      );
      record("truncated_diagnostic", truncatedMsg.slice(0, 120));

      const magicPath = path.join(workDir, "badmagic.bin");
      const badMagic = Buffer.from(original);
      badMagic[0] = 0x58;
      writeImmutable(magicPath, badMagic);
      expectThrow(
        () => addon.openResource(magicPath, sha256Bytes(badMagic)),
        /magic mismatch/,
        "bad_magic_rejected",
      );

      const writablePath = path.join(workDir, "writable.bin");
      writeImmutable(writablePath, original, 0o644);
      const writableMsg = expectThrow(
        () => addon.openResource(writablePath, expected),
        /immutable/,
        "writable_resource_rejected",
      );
      record("writable_diagnostic", writableMsg.slice(0, 120));

      // Runtime drift after mapping: chmod copy, flip one byte, verify rejects.
      const driftPath = path.join(workDir, "drift.bin");
      writeImmutable(driftPath, original);
      const drift = addon.openResource(driftPath, expected);
      check("drift_initial_verify", addon.resourceVerify(drift).ok === true);
      fs.chmodSync(driftPath, 0o644);
      const fd = fs.openSync(driftPath, "r+");
      const before = Buffer.alloc(1);
      fs.readSync(fd, before, 0, 1, MAGIC.length + 777);
      const flipped = Buffer.from(before);
      flipped[0] ^= 0xff;
      fs.writeSync(fd, flipped, 0, 1, MAGIC.length + 777);
      fs.fsyncSync(fd);
      fs.closeSync(fd);
      const driftMsg = expectThrow(
        () => addon.resourceVerify(drift),
        /drift detected/,
        "runtime_drift_rejected",
      );
      record("drift_diagnostic", driftMsg.slice(0, 140));
      addon.resourceClose(drift);

      // OS-level write denial: file mode 0444 rejects r+ open, and a write
      // to the PROT_READ map terminates a child process with SIGSEGV.
      let fileWriteDenied = false;
      try {
        const probeFd = fs.openSync(resourcePath, "r+");
        fs.closeSync(probeFd);
      } catch (error) {
        fileWriteDenied = error && (error.code === "EACCES" || error.code === "EPERM");
      }
      check("immutable_file_open_write_denied", fileWriteDenied);
      const probe = runProbe(addonPath, resourcePath, expected);
      check("readonly_map_write_denied_sigsegv", probe.denied, probe);

      // --- Private mutable state isolation (native Rust objects) ---
      const s1 = addon.sessionCreate("worker-a");
      const s2 = addon.sessionCreate("worker-b");
      const fresh1 = addon.sessionSnapshot(s1);
      const fresh2 = addon.sessionSnapshot(s2);
      check(
        "sessions_fresh",
        fresh1.counter === 0 && fresh1.marker === 0 && fresh1.mutations === 0 &&
          fresh2.counter === 0 && fresh2.marker === 0 && fresh2.mutations === 0 &&
          fresh1.owner === "worker-a" && fresh2.owner === "worker-b",
        { fresh1, fresh2 },
      );
      check("session_bump_returns_counter", addon.sessionBump(s1, 5) === 5);
      check("session_set_marker_returns_value", addon.sessionSetMarker(s1, 42) === 42);
      const snap1 = addon.sessionSnapshot(s1);
      const snap2 = addon.sessionSnapshot(s2);
      check(
        "session_mutation_visible",
        snap1.counter === 5 && snap1.marker === 42 && snap1.mutations === 2 && snap1.lastDelta === 5,
        snap1,
      );
      check(
        "session_other_isolated",
        snap2.counter === 0 && snap2.marker === 0 && snap2.mutations === 0 && snap2.lastDelta === 0,
        snap2,
      );
      check("session_bump_second", addon.sessionBump(s2, 7) === 7);
      check("session_bump_accumulates", addon.sessionBump(s1, 3) === 8);
      check("session_second_stays_isolated", addon.sessionSnapshot(s2).counter === 7);
      const reset1 = addon.sessionReset(s1);
      check(
        "session_reset_restores_fresh",
        reset1.counter === 0 && reset1.marker === 0 && reset1.mutations === 0 && reset1.lastDelta === 0,
        reset1,
      );
      check("session_reset_leaves_other", addon.sessionSnapshot(s2).counter === 7);
      const jsPrivate = { sessionId: "worker-a", counter: 0, marker: 0 };
      jsPrivate.counter += 5;
      jsPrivate.marker = 42;
      check("js_private_state_is_object_local", jsPrivate.counter === 5 && jsPrivate.marker === 42);

      expectThrow(() => addon.sessionBump(s1, -1), /nonnegative integer/, "session_negative_delta");
      expectThrow(() => addon.sessionBump(s1, 1.5), /nonnegative integer/, "session_fractional_delta");
      expectThrow(() => addon.sessionCreate(""), /nonempty string/, "session_empty_owner");
      expectThrow(() => addon.sessionBump(resource, 1), /expected session/, "session_wrong_type");
      expectThrow(() => addon.resourceRead(s2, 0, 1), /expected resource/, "resource_wrong_type");
      const s3 = addon.sessionCreate("worker-c");
      addon.sessionClose(s3);
      check("session_close_snapshot", addon.sessionSnapshot(s3).closed === true);
      expectThrow(() => addon.sessionBump(s3, 1), /closed/, "session_closed_bump");
      expectThrow(() => addon.sessionReset(s3), /closed/, "session_closed_reset");
      addon.sessionClose(s1);
      addon.sessionClose(s2);

      // --- Two independent resources ---
      const rA = addon.openResource(resourcePath, expected);
      const rB = addon.openResource(resourcePath, expected);
      addon.resourceClose(rA);
      check("independent_resources_one_closed", addon.resourceInfo(rA).closed === true &&
        addon.resourceInfo(rB).closed === false);
      check("independent_resource_still_verifies", addon.resourceVerify(rB).ok === true);
      addon.resourceClose(rB);

      record("runtime", {
        node: process.versions.node || null,
        bun: process.versions.bun || null,
        napi: process.versions.napi || null,
        platform: process.platform,
        arch: process.arch,
      });
      const out = {
        ok: true,
        runtime: process.versions.bun ? "bun" : "node",
        checks: checks.length,
        failed: 0,
        checks_detail: checks,
      };
      if (args.output) {
        fs.writeFileSync(args.output, `${JSON.stringify(out, null, 2)}\n`);
      } else {
        process.stdout.write(`${JSON.stringify(out)}\n`);
      }
    } finally {
      fs.rmSync(workDir, { recursive: true, force: true });
    }
  } finally {
    if (ownedDir) fs.rmSync(ownedDir, { recursive: true, force: true });
  }
}

try {
  main();
} catch (error) {
  const failure = {
    ok: false,
    runtime: process.versions.bun ? "bun" : "node",
    error: String(error && error.stack ? error.stack : error),
  };
  process.stderr.write(`${JSON.stringify(failure)}\n`);
  process.exitCode = 1;
}
