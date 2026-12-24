#!/usr/bin/env python3
"""Shared native binary across offline Playwright browsers and Node (M7).

Each host owns the same small stateful JavaScript application:

    var total = 0;
    function scale(x, y) { return x * y; }
    function step(amount, rate) { total = total + scale(amount, rate); return total; }

A single supplied native executable is used by every host.  The executable is
kept alive for a scenario, reads JSON lines of [integer, integer] from stdin,
writes one integer line per request to stdout, starts with state 0, and exits
on stdin EOF.  Python performs only browser/Node I/O, transport validation and
trace comparisons.  The arithmetic itself runs in the JS application or in the
supplied native executable.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import select
import shutil
import subprocess
import sys
import time
from pathlib import Path

DEFAULT_SOURCE = """\
var total = 0;

function scale(x, y) {
  return x * y;
}

function step(amount, rate) {
  total = total + scale(amount, rate);
  return total;
}
"""

# Deterministic (amount, rate) pairs.  Results remain safe integers in JS.
INPUTS = [
    [3, 4],
    [5, -2],
    [0, 17],
    [10, 10],
    [-7, 3],
    [2, 9],
    [1, 0],
    [-4, -5],
    [25, 8],
    [100, 3],
]

DEFAULT_FAIL_INDICES = [2, 5, 8]
PAGE_TITLE = "shared stateful browser pilot"

PAGE_HTML = f"""<!doctype html>
<meta charset="utf-8">
<title>{PAGE_TITLE}</title>
<main id="app">
  <h1>Shared stateful step</h1>
  <output id="total-output" data-value=""></output>
  <ol id="callback-log"></ol>
</main>
"""

HOST_JS = r"""(function () {
  'use strict';

  const state = {
    delegateEnabled: false,
    callbacks: [],
    callbacksEmitted: 0,
    sources: [],
    bindingAttempts: 0,
    nativeSuccess: 0,
    fallbackCalls: 0,
    localCalls: 0,
    errors: [],
    nativeTotal: 0,
  };

  function saveTotal(value) {
    // The owned source declares top-level `var total`, which is a writable
    // global property in a classic script.  Keeping it in sync after native
    // success lets a later local fallback continue from the correct total.
    window.total = value;
  }

  function snapshotDom() {
    const output = document.getElementById('total-output');
    const items = Array.from(document.querySelectorAll('#callback-log li')).map((li) => ({
      text: li.textContent,
      seq: li.dataset.seq,
      op: li.dataset.op,
      value: li.dataset.value,
    }));
    return {
      title: document.title,
      outputText: output.textContent,
      outputValueAttr: output.dataset.value,
      callbackItems: items,
    };
  }

  function emitCallback(value, opIndex, source) {
    state.callbacksEmitted += 1;
    const seq = state.callbacksEmitted;
    state.callbacks.push({ seq: seq, op: opIndex, value: value });
    state.sources.push(source);

    const output = document.getElementById('total-output');
    output.textContent = String(value);
    output.dataset.value = String(value);

    const li = document.createElement('li');
    li.textContent = String(value);
    li.dataset.seq = String(seq);
    li.dataset.op = String(opIndex);
    li.dataset.value = String(value);
    document.getElementById('callback-log').appendChild(li);
  }

  function computeLocal(amount, rate) {
    const value = window.step(amount, rate);
    if (!Number.isSafeInteger(value)) {
      throw new Error('local non-safe-integer result: ' + String(value));
    }
    return value;
  }

  async function computeStep(amount, rate, opIndex) {
    if (state.delegateEnabled && typeof window.ozmaNativeStep === 'function') {
      state.bindingAttempts += 1;
      try {
        const reply = await window.ozmaNativeStep({
          operation: 'step',
          opIndex: opIndex,
          args: [amount, rate],
        });
        if (!Number.isSafeInteger(reply)) {
          throw new Error('native result is not a safe integer: ' + String(reply));
        }
        // A prior local fallback advanced the JS total without advancing the
        // persistent native process.  Reconcile the native cumulative result
        // with that missed delta instead of replaying or resetting the native
        // process, so failed calls stay undispatched and later native calls
        // continue on the same persistent process.
        const reconciled = reply + (window.total - state.nativeTotal);
        if (!Number.isSafeInteger(reconciled)) {
          throw new Error('native reconciled result is not a safe integer: ' + String(reconciled));
        }
        state.nativeTotal = reply;
        state.nativeSuccess += 1;
        saveTotal(reconciled);
        return { value: reconciled, source: 'native' };
      } catch (error) {
        if (!String(error).includes('injected binding failure at operation ' + opIndex)) throw error;
        state.errors.push(String(error && error.message ? error.message : error));
        state.fallbackCalls += 1;
        const value = computeLocal(amount, rate);
        return { value: value, source: 'fallback' };
      }
    }

    // Disabled (or no binding): decide locally before any dispatch attempt.
    state.localCalls += 1;
    return { value: computeLocal(amount, rate), source: 'local' };
  }

  function resetState(options) {
    if (typeof window.step !== 'function') {
      throw new Error('source must define top-level function step');
    }
    if (!('total' in window)) {
      throw new Error('source must declare top-level var total');
    }
    state.delegateEnabled = Boolean(options && options.delegateEnabled);
    state.callbacks = [];
    state.callbacksEmitted = 0;
    state.sources = [];
    state.bindingAttempts = 0;
    state.nativeSuccess = 0;
    state.fallbackCalls = 0;
    state.localCalls = 0;
    state.errors = [];
    state.nativeTotal = 0;
    saveTotal(0);

    const output = document.getElementById('total-output');
    output.textContent = '';
    output.dataset.value = '';
    const log = document.getElementById('callback-log');
    while (log.firstChild) {
      log.removeChild(log.firstChild);
    }
  }

  async function runOperations(operations) {
    for (let i = 0; i < operations.length; i += 1) {
      const amount = operations[i][0];
      const rate = operations[i][1];
      if (!Number.isInteger(amount) || !Number.isInteger(rate)) {
        throw new Error('operation arguments must be integers');
      }
      const computed = await computeStep(amount, rate, i);
      // The single callback point for this operation.  A failed dispatch is
      // converted to a local fallback before reaching here, so it cannot emit
      // a second callback.
      emitCallback(computed.value, i, computed.source);
    }
    return {
      callbacks: state.callbacks.slice(),
      dom: snapshotDom(),
      diagnostics: {
        bindingAttempts: state.bindingAttempts,
        nativeSuccess: state.nativeSuccess,
        fallbackCalls: state.fallbackCalls,
        localCalls: state.localCalls,
        sources: state.sources.slice(),
        errors: state.errors.slice(),
        callbacksEmitted: state.callbacksEmitted,
      },
    };
  }

  window.__sharedBrowserPilot = {
    configure(options) {
      resetState(options);
    },
    runOperations,
  };
})();
"""

NODE_HARNESS = r"""
'use strict';
const fs = require('fs');
const vm = require('vm');
const { spawn } = require('child_process');

class NativeProcess {
  constructor(binary, timeoutMs) {
    this.binary = binary;
    this.timeoutMs = timeoutMs || 30000;
    this.requests = 0;
    this.bindingCalls = 0;
    this.injectedFailures = 0;
    this.buffer = '';
    this.stderr = '';
    this.error = null;
    this.waiter = null;
    this.proc = spawn(binary, [], { stdio: ['pipe', 'pipe', 'pipe'] });
    this.proc.stdout.setEncoding('utf8');
    this.proc.stderr.setEncoding('utf8');
    this.proc.stdout.on('data', (chunk) => {
      this.buffer += chunk;
      this._drain();
    });
    this.proc.stderr.on('data', (chunk) => {
      this.stderr += chunk;
    });
    this.proc.stdout.on('end', () => {
      if (this.waiter) {
        const waiter = this.waiter;
        this.waiter = null;
        waiter.reject(new Error('native process closed stdout before replying'));
      }
    });
    const failWaiter = (err) => {
      this.error = err;
      if (this.waiter) {
        const waiter = this.waiter;
        this.waiter = null;
        waiter.reject(err);
      }
    };
    this.proc.stdin.on('error', failWaiter);
    this.proc.on('error', failWaiter);
    this.exitPromise = new Promise((resolve) => {
      this.proc.on('close', (code, signal) => resolve({ code, signal }));
      this.proc.on('error', () => resolve({ code: -1, signal: null }));
    });
  }

  _drain() {
    if (!this.waiter) return;
    const idx = this.buffer.indexOf('\n');
    if (idx < 0) return;
    const line = this.buffer.slice(0, idx);
    this.buffer = this.buffer.slice(idx + 1);
    const waiter = this.waiter;
    this.waiter = null;
    waiter.resolve(line);
  }

  _sendLine(line) {
    return new Promise((resolve, reject) => {
      if (this.waiter) {
        reject(new Error('concurrent native request'));
        return;
      }
      this.waiter = { resolve, reject };
      this.proc.stdin.write(line + '\n', (err) => {
        if (err && this.waiter) {
          const waiter = this.waiter;
          this.waiter = null;
          waiter.reject(err);
        }
      });
      this._drain();
    });
  }

  async step(args) {
    this.requests += 1;
    const line = await this._sendLine(JSON.stringify([args[0], args[1]]));
    const text = line.trim();
    if (!/^[+-]?\d+$/.test(text)) {
      throw new Error('native process returned non-integer line: ' + JSON.stringify(line));
    }
    return Number(text);
  }

  async close() {
    let error = this.error ? String(this.error.message || this.error) : null;
    try {
      this.proc.stdin.end();
    } catch (err) {
      error = error || String(err);
    }
    let timer = null;
    const timed = new Promise((resolve) => {
      timer = setTimeout(() => {
        try { this.proc.kill('SIGKILL'); } catch (err) {}
        resolve({ code: null, signal: 'SIGKILL', timedOut: true });
      }, this.timeoutMs);
    });
    const exited = await Promise.race([this.exitPromise, timed]);
    if (timer) clearTimeout(timer);
    if (exited.timedOut) {
      error = error || 'native process did not exit after stdin EOF';
    }
    const trailing = this.buffer;
    return {
      binary: this.binary,
      requests: this.requests,
      eofClosed: true,
      returncode: exited.code,
      signal: exited.signal,
      trailingStdout: trailing,
      stderr: this.stderr,
      error: error,
      ok: !error && exited.code === 0 && !trailing.trim(),
    };
  }
}

async function runScenario(source, inputs, binary, enabled, failSet) {
  const context = vm.createContext({});
  vm.runInContext(source, context, { filename: 'owned_source.js' });
  if (typeof context.step !== 'function') {
    throw new Error('source must define top-level function step');
  }
  if (!('total' in context)) {
    throw new Error('source must declare top-level var total');
  }
  context.total = 0;

  const state = {
    callbacks: [],
    callbacksEmitted: 0,
    sources: [],
    bindingAttempts: 0,
    nativeSuccess: 0,
    fallbackCalls: 0,
    localCalls: 0,
    errors: [],
    nativeTotal: 0,
  };
  const dom = {
    title: 'shared stateful browser pilot',
    outputText: '',
    outputValueAttr: '',
    callbackItems: [],
  };

  function emitCallback(value, opIndex, sourceName) {
    state.callbacksEmitted += 1;
    const seq = state.callbacksEmitted;
    state.callbacks.push({ seq: seq, op: opIndex, value: value });
    state.sources.push(sourceName);
    dom.outputText = String(value);
    dom.outputValueAttr = String(value);
    dom.callbackItems.push({
      text: String(value),
      seq: String(seq),
      op: String(opIndex),
      value: String(value),
    });
  }

  function computeLocal(amount, rate) {
    const value = context.step(amount, rate);
    if (!Number.isSafeInteger(value)) {
      throw new Error('local non-safe-integer result: ' + String(value));
    }
    return value;
  }

  const native = binary ? new NativeProcess(binary, 30000) : null;

  async function computeStep(amount, rate, opIndex) {
    if (enabled && binary) {
      state.bindingAttempts += 1;
      native.bindingCalls += 1;
      try {
        if (failSet.has(opIndex)) {
          native.injectedFailures += 1;
          throw new Error('injected binding failure at operation ' + opIndex);
        }
        const reply = await native.step([amount, rate]);
        if (!Number.isSafeInteger(reply)) {
          throw new Error('native result is not a safe integer: ' + String(reply));
        }
        // Reconcile the persistent native process after any earlier local
        // fallback without replaying the failed call or restarting the binary.
        const reconciled = reply + (context.total - state.nativeTotal);
        if (!Number.isSafeInteger(reconciled)) {
          throw new Error('native reconciled result is not a safe integer: ' + String(reconciled));
        }
        state.nativeTotal = reply;
        state.nativeSuccess += 1;
        context.total = reconciled;
        return { value: reconciled, source: 'native' };
      } catch (error) {
        if (!failSet.has(opIndex)) throw error;
        state.errors.push(String(error && error.message ? error.message : error));
        state.fallbackCalls += 1;
        return { value: computeLocal(amount, rate), source: 'fallback' };
      }
    }

    state.localCalls += 1;
    return { value: computeLocal(amount, rate), source: 'local' };
  }

  let nativeSummary = null;
  try {
    for (let i = 0; i < inputs.length; i += 1) {
      const amount = inputs[i][0];
      const rate = inputs[i][1];
      if (!Number.isInteger(amount) || !Number.isInteger(rate)) {
        throw new Error('operation arguments must be integers');
      }
      const computed = await computeStep(amount, rate, i);
      emitCallback(computed.value, i, computed.source);
    }
  } finally {
    if (native) {
      nativeSummary = await native.close();
    }
  }

  return {
    trace: {
      callbacks: state.callbacks.slice(),
      dom: dom,
    },
    diagnostics: {
      bindingAttempts: state.bindingAttempts,
      nativeSuccess: state.nativeSuccess,
      fallbackCalls: state.fallbackCalls,
      localCalls: state.localCalls,
      sources: state.sources.slice(),
      errors: state.errors.slice(),
      callbacksEmitted: state.callbacksEmitted,
    },
    transport: {
      bindingCalls: native ? native.bindingCalls : 0,
      nativeDispatches: nativeSummary ? nativeSummary.requests : 0,
      injectedFailures: native ? native.injectedFailures : 0,
      nativeProcess: nativeSummary,
    },
  };
}

(async () => {
  const request = JSON.parse(fs.readFileSync(0, 'utf8'));
  const inputs = request.inputs;
  const source = request.source;
  const binary = request.binary;
  const failSet = new Set(request.failIndices || []);
  const specs = [
    ['baseline', null, false, new Set()],
    ['delegated', binary, true, new Set()],
    ['disabled', binary, false, new Set()],
    ['failure_fallback', binary, true, failSet],
  ];
  const scenarios = {};
  for (const [name, bin, enabled, failures] of specs) {
    scenarios[name] = await runScenario(source, inputs, bin, enabled, failures);
  }
  process.stdout.write(JSON.stringify({ scenarios: scenarios }) + '\n');
})().catch((error) => {
  process.stderr.write(String(error && error.stack ? error.stack : error) + '\n');
  process.exit(1);
});
"""


class NativeProcess:
    """Persistent protocol client: request line in, integer line out, EOF close."""

    def __init__(self, binary: Path, timeout: float = 30.0):
        self.binary = binary.resolve()
        if not self.binary.is_file():
            raise FileNotFoundError(f"native binary not found: {self.binary}")
        if not os.access(self.binary, os.X_OK):
            raise PermissionError(f"native binary is not executable: {self.binary}")
        self.timeout = timeout
        self.requests = 0
        self._buffer = bytearray()
        self._closed = False
        self._summary: dict | None = None
        self.proc = subprocess.Popen(
            [str(self.binary)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
        )

    def _read_line(self) -> bytes:
        deadline = time.monotonic() + self.timeout
        while True:
            idx = self._buffer.find(b"\n")
            if idx >= 0:
                line = bytes(self._buffer[:idx])
                del self._buffer[:idx + 1]
                return line
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("timed out waiting for native integer output line")
            assert self.proc.stdout is not None
            ready, _, _ = select.select([self.proc.stdout], [], [], remaining)
            if not ready:
                raise TimeoutError("timed out waiting for native integer output line")
            chunk = os.read(self.proc.stdout.fileno(), 65536)
            if not chunk:
                raise RuntimeError(
                    "native process closed stdout before replying "
                    f"(returncode={self.proc.poll()})"
                )
            self._buffer.extend(chunk)

    def step(self, args: list[int]) -> int:
        if self._closed:
            raise RuntimeError("native process is already closed")
        if not isinstance(args, list) or len(args) != 2:
            raise ValueError("native request expects two integers")
        if not all(isinstance(value, int) and not isinstance(value, bool)
                   for value in args):
            raise ValueError("native request expects two integers")
        amount, rate = args
        line = json.dumps([amount, rate], separators=(",", ":")) + "\n"
        assert self.proc.stdin is not None
        try:
            self.proc.stdin.write(line.encode("utf-8"))
            self.proc.stdin.flush()
        except OSError as error:
            raise RuntimeError(f"writing native request failed: {error}") from error
        raw = self._read_line()
        text = raw.decode("utf-8", "replace").strip()
        if not re.fullmatch(r"[+-]?\d+", text):
            raise RuntimeError(f"native process returned non-integer line {raw!r}")
        self.requests += 1
        return int(text)

    def close(self) -> dict:
        if self._summary is not None:
            return self._summary
        self._closed = True
        error: str | None = None
        try:
            if self.proc.stdin is not None:
                self.proc.stdin.close()
        except OSError as exc:
            error = f"closing stdin failed: {exc}"
        returncode: int | None = None
        try:
            returncode = self.proc.wait(timeout=self.timeout)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            try:
                self.proc.wait(timeout=self.timeout)
            except subprocess.TimeoutExpired:
                pass
            returncode = self.proc.returncode
            error = "native process did not exit after stdin EOF"
        rest = b""
        if self.proc.stdout is not None:
            try:
                rest = self.proc.stdout.read() or b""
            except (OSError, ValueError):
                pass
            finally:
                try:
                    self.proc.stdout.close()
                except OSError:
                    pass
        stderr_data = b""
        if self.proc.stderr is not None:
            try:
                stderr_data = self.proc.stderr.read() or b""
            except (OSError, ValueError):
                pass
            finally:
                try:
                    self.proc.stderr.close()
                except OSError:
                    pass
        trailing = (bytes(self._buffer) + rest).decode("utf-8", "replace")
        self._buffer.clear()
        stderr_text = stderr_data.decode("utf-8", "replace")
        self._summary = {
            "binary": str(self.binary),
            "requests": self.requests,
            "eofClosed": True,
            "returncode": returncode,
            "trailingStdout": trailing,
            "stderr": stderr_text,
            "error": error,
            "ok": error is None and returncode == 0 and not trailing.strip(),
        }
        return self._summary


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run_browser_scenario(
    browser,
    *,
    source: str,
    host_js: str,
    inputs: list[list[int]],
    binary: Path | None,
    enabled: bool,
    fail_indices: set[int],
    timeout: float,
) -> dict:
    context = browser.new_context(service_workers="block")
    page = context.new_page()
    page.route("**/*", lambda route: route.abort())
    page.set_content(PAGE_HTML)

    native: NativeProcess | None = None
    binding_calls = 0
    injected_failures = 0

    if binary is not None:
        native = NativeProcess(binary, timeout=timeout)

        def handler(payload):
            nonlocal binding_calls, injected_failures
            binding_calls += 1
            if not isinstance(payload, dict):
                raise TypeError("native request must be an object")
            if payload.get("operation") != "step":
                raise ValueError("unexpected native operation")
            op_index = payload.get("opIndex")
            if isinstance(op_index, bool) or not isinstance(op_index, int):
                raise TypeError("native opIndex must be an integer")
            if op_index in fail_indices:
                injected_failures += 1
                raise RuntimeError(f"injected binding failure at operation {op_index}")
            args = payload.get("args")
            if not isinstance(args, list) or len(args) != 2:
                raise ValueError("native request args must have two integers")
            if not all(isinstance(value, int) and not isinstance(value, bool)
                       for value in args):
                raise ValueError("native request args must be integers")
            return native.step(args)

        page.expose_function("ozmaNativeStep", handler)

    native_summary = None
    try:
        page.add_script_tag(content=source)
        page.add_script_tag(content=host_js)
        page.evaluate(
            "(enabled) => window.__sharedBrowserPilot.configure({delegateEnabled: enabled})",
            enabled,
        )
        result = page.evaluate(
            "(ops) => window.__sharedBrowserPilot.runOperations(ops)", inputs
        )
    finally:
        if native is not None:
            native_summary = native.close()
        context.close()

    transport = {
        "bindingCalls": binding_calls,
        "nativeDispatches": native_summary["requests"] if native_summary else 0,
        "injectedFailures": injected_failures,
        "nativeProcess": native_summary,
    }
    return {
        "trace": {
            "callbacks": result["callbacks"],
            "dom": result["dom"],
        },
        "diagnostics": result["diagnostics"],
        "transport": transport,
    }


def run_browser_engine(
    playwright,
    engine_name: str,
    *,
    source: str,
    host_js: str,
    inputs: list[list[int]],
    binary: Path,
    fail_indices: set[int],
    timeout: float,
) -> dict:
    browser_type = getattr(playwright, engine_name)
    browser = browser_type.launch(headless=True)
    try:
        version = browser.version
        specs = [
            ("baseline", None, False, set()),
            ("delegated", binary, True, set()),
            ("disabled", binary, False, set()),
            ("failure_fallback", binary, True, set(fail_indices)),
        ]
        scenarios = {}
        for name, binary_path, enabled, failures in specs:
            scenarios[name] = run_browser_scenario(
                browser,
                source=source,
                host_js=host_js,
                inputs=inputs,
                binary=binary_path,
                enabled=enabled,
                fail_indices=failures,
                timeout=timeout,
            )
        return {
            "engine": f"{engine_name} {version}",
            "scenarios": scenarios,
        }
    finally:
        browser.close()


def run_node_host(
    node_cmd: str,
    *,
    source: str,
    inputs: list[list[int]],
    binary: Path,
    fail_indices: list[int],
    timeout: float,
) -> dict:
    payload = {
        "source": source,
        "inputs": inputs,
        "binary": str(binary.resolve()),
        "failIndices": fail_indices,
    }
    proc = subprocess.run(
        [node_cmd, "-e", NODE_HARNESS],
        input=json.dumps(payload),
        text=True,
        capture_output=True,
        timeout=max(timeout * 4, 120),
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"Node harness failed (rc={proc.returncode})\n"
            f"stdout: {proc.stdout}\nstderr: {proc.stderr}"
        )
    return json.loads(proc.stdout)


def validate_trace(trace: dict, inputs: list[list[int]], label: str) -> list[str]:
    failures: list[str] = []
    callbacks = trace.get("callbacks")
    dom = trace.get("dom")
    if not isinstance(callbacks, list) or len(callbacks) != len(inputs):
        failures.append(
            f"{label}: callback count {len(callbacks) if isinstance(callbacks, list) else '?'} "
            f"!= {len(inputs)}"
        )
        return failures
    for index, callback in enumerate(callbacks):
        if callback.get("seq") != index + 1:
            failures.append(f"{label}: callback {index} seq {callback.get('seq')} != {index + 1}")
        if callback.get("op") != index:
            failures.append(f"{label}: callback {index} op {callback.get('op')} != {index}")
        value = callback.get("value")
        if isinstance(value, bool) or not isinstance(value, int):
            failures.append(f"{label}: callback {index} value is not an integer")
    if not isinstance(dom, dict):
        failures.append(f"{label}: DOM snapshot missing")
        return failures
    if dom.get("title") != PAGE_TITLE:
        failures.append(f"{label}: page title mismatch")
    items = dom.get("callbackItems")
    if not isinstance(items, list) or len(items) != len(inputs):
        failures.append(f"{label}: DOM callback item count mismatch")
        return failures
    for index, (item, callback) in enumerate(zip(items, callbacks)):
        value = callback.get("value")
        expected = {
            "text": str(value),
            "seq": str(index + 1),
            "op": str(index),
            "value": str(value),
        }
        if item != expected:
            failures.append(f"{label}: DOM callback item {index} mismatch: {item} != {expected}")
    if callbacks:
        last_value = str(callbacks[-1].get("value"))
        if dom.get("outputText") != last_value or dom.get("outputValueAttr") != last_value:
            failures.append(f"{label}: DOM output does not match final callback value")
    return failures


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Run shared stateful JS app in offline Firefox, Chromium and Node "
                    "with one native binary."
    )
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--source", type=Path, default=None)
    parser.add_argument("--catalog", type=Path, help="require matching meter source and local artifact pins")
    parser.add_argument("--fail-indices", default=",".join(str(i) for i in DEFAULT_FAIL_INDICES))
    parser.add_argument("--timeout", default=30.0, type=float)
    args = parser.parse_args()

    binary = args.binary.resolve()
    if not binary.is_file():
        raise FileNotFoundError(f"native binary not found: {binary}")
    if not os.access(binary, os.X_OK):
        raise PermissionError(f"native binary is not executable: {binary}")

    if args.source is not None:
        source_path = args.source.resolve()
        source = source_path.read_text(encoding="utf-8")
        default_source = False
    else:
        source_path = None
        source = DEFAULT_SOURCE
        default_source = True

    if args.catalog:
        report = json.loads(args.catalog.read_bytes())
        if (sha256_file(binary) != report['local_catalog']['meter']['pins']['main']
                or hashlib.sha256(source.encode()).hexdigest() != report['meter']['plain']['source']):
            raise ValueError('meter source or executable drift')

    fail_indices = [int(part) for part in args.fail_indices.split(",") if part.strip()]
    fail_set = set(fail_indices)
    if any(index < 0 or index >= len(INPUTS) for index in fail_indices):
        raise ValueError("fail indices must be within the operation list")

    node_cmd = shutil.which("node")
    if node_cmd is None:
        raise RuntimeError("node executable not found in PATH")
    node_version = subprocess.run(
        [node_cmd, "--version"], text=True, capture_output=True, check=True
    ).stdout.strip()

    from playwright.sync_api import sync_playwright

    hosts: dict[str, dict] = {}
    with sync_playwright() as playwright:
        for engine_name in ("firefox", "chromium"):
            hosts[engine_name] = run_browser_engine(
                playwright,
                engine_name,
                source=source,
                host_js=HOST_JS,
                inputs=INPUTS,
                binary=binary,
                fail_indices=fail_set,
                timeout=args.timeout,
            )

    node_output = run_node_host(
        node_cmd,
        source=source,
        inputs=INPUTS,
        binary=binary,
        fail_indices=fail_indices,
        timeout=args.timeout,
    )
    hosts["node"] = {
        "engine": f"node {node_version}",
        "scenarios": node_output["scenarios"],
    }

    hosts = {name: hosts[name] for name in ("firefox", "chromium", "node")}
    host_names = ("firefox", "chromium", "node")

    failures: list[str] = []
    controls: dict[str, dict] = {}
    baseline_ok = True
    delegated_ok = True
    disabled_ok = True
    failure_ok = True
    process_ok = True

    def note(bucket: str, condition: bool, message: str) -> bool:
        if not condition:
            failures.append(message)
        return condition

    process_binaries: set[str] = set()

    for host in host_names:
        scenarios = hosts[host]["scenarios"]
        base = scenarios["baseline"]
        base_trace = base["trace"]
        base_checks = validate_trace(base_trace, INPUTS, f"{host}.baseline")
        if base_checks:
            baseline_ok = False
            failures.extend(base_checks)
        dd = base["diagnostics"]
        transport = base["transport"]
        baseline_ok = note(
            "baseline",
            dd["bindingAttempts"] == 0
            and dd["nativeSuccess"] == 0
            and dd["fallbackCalls"] == 0
            and dd["localCalls"] == len(INPUTS)
            and dd["sources"] == ["local"] * len(INPUTS)
            and dd["errors"] == []
            and dd["callbacksEmitted"] == len(INPUTS)
            and transport["bindingCalls"] == 0
            and transport["nativeDispatches"] == 0
            and transport["nativeProcess"] is None,
            f"{host}: baseline diagnostics/transport mismatch",
        ) and baseline_ok
        controls[f"{host}.baseline"] = {
            "callback_count": len(base_trace["callbacks"]),
            "diagnostics": dd,
            "transport": transport,
        }

        delegated = scenarios["delegated"]
        delegated_trace = delegated["trace"]
        ok = True
        ok = note("delegated", delegated_trace == base_trace,
                  f"{host}: delegated trace differs from baseline") and ok
        trace_failures = validate_trace(delegated_trace, INPUTS, f"{host}.delegated")
        if trace_failures:
            ok = False
            failures.extend(trace_failures)
        dd = delegated["diagnostics"]
        transport = delegated["transport"]
        process = transport["nativeProcess"]
        ok = note(
            "delegated",
            dd["bindingAttempts"] == len(INPUTS)
            and dd["nativeSuccess"] == len(INPUTS)
            and dd["fallbackCalls"] == 0
            and dd["localCalls"] == 0
            and dd["sources"] == ["native"] * len(INPUTS)
            and dd["errors"] == []
            and dd["callbacksEmitted"] == len(INPUTS)
            and transport["bindingCalls"] == len(INPUTS)
            and transport["nativeDispatches"] == len(INPUTS)
            and transport["injectedFailures"] == 0
            and process is not None
            and process["requests"] == len(INPUTS)
            and process["ok"]
            and process.get("eofClosed") is True,
            f"{host}: delegated did not use the native process for every operation",
        ) and ok
        if process is not None:
            process_binaries.add(process["binary"])
            process_ok = note("process", process["ok"], f"{host}: delegated native process not clean") and process_ok
        delegated_ok = note("delegated", ok, f"{host}: delegated checks failed") and delegated_ok
        controls[f"{host}.delegated"] = {
            "matches_baseline": delegated_trace == base_trace,
            "diagnostics": dd,
            "transport": transport,
        }

        disabled = scenarios["disabled"]
        disabled_trace = disabled["trace"]
        ok = True
        ok = note("disabled", disabled_trace == base_trace,
                  f"{host}: disabled trace differs from baseline") and ok
        trace_failures = validate_trace(disabled_trace, INPUTS, f"{host}.disabled")
        if trace_failures:
            ok = False
            failures.extend(trace_failures)
        dd = disabled["diagnostics"]
        transport = disabled["transport"]
        process = transport["nativeProcess"]
        ok = note(
            "disabled",
            dd["bindingAttempts"] == 0
            and dd["nativeSuccess"] == 0
            and dd["fallbackCalls"] == 0
            and dd["localCalls"] == len(INPUTS)
            and dd["sources"] == ["local"] * len(INPUTS)
            and dd["errors"] == []
            and dd["callbacksEmitted"] == len(INPUTS)
            and transport["bindingCalls"] == 0
            and transport["nativeDispatches"] == 0
            and transport["injectedFailures"] == 0
            and process is not None
            and process["requests"] == 0
            and process["ok"],
            f"{host}: disabled path dispatched or did not compute locally once per op",
        ) and ok
        if process is not None:
            process_binaries.add(process["binary"])
            process_ok = note("process", process["ok"], f"{host}: disabled native process not clean") and process_ok
        disabled_ok = note("disabled", ok, f"{host}: disabled checks failed") and disabled_ok
        controls[f"{host}.disabled"] = {
            "matches_baseline": disabled_trace == base_trace,
            "fallback_before_dispatch": (
                transport["bindingCalls"] == 0
                and transport["nativeDispatches"] == 0
                and dd["bindingAttempts"] == 0
            ),
            "diagnostics": dd,
            "transport": transport,
        }

        failure = scenarios["failure_fallback"]
        failure_trace = failure["trace"]
        dd = failure["diagnostics"]
        transport = failure["transport"]
        process = transport["nativeProcess"]
        expected_sources = [
            "fallback" if index in fail_set else "native" for index in range(len(INPUTS))
        ]
        callback_count = len(failure_trace.get("callbacks", []))
        duplicate_callback = dd["callbacksEmitted"] != len(INPUTS) or callback_count != len(INPUTS)
        ok = True
        ok = note("failure", failure_trace == base_trace,
                  f"{host}: failure fallback trace differs from baseline") and ok
        trace_failures = validate_trace(failure_trace, INPUTS, f"{host}.failure_fallback")
        if trace_failures:
            ok = False
            failures.extend(trace_failures)
        ok = note(
            "failure",
            dd["bindingAttempts"] == len(INPUTS)
            and dd["nativeSuccess"] == len(INPUTS) - len(fail_indices)
            and dd["fallbackCalls"] == len(fail_indices)
            and dd["localCalls"] == 0
            and dd["sources"] == expected_sources
            and len(dd["errors"]) == len(fail_indices)
            and not duplicate_callback
            and transport["bindingCalls"] == len(INPUTS)
            and transport["nativeDispatches"] == len(INPUTS) - len(fail_indices)
            and transport["injectedFailures"] == len(fail_indices)
            and process is not None
            and process["requests"] == len(INPUTS) - len(fail_indices)
            and process["ok"],
            f"{host}: failure fallback lost/duplicated callback or dispatched a failed call",
        ) and ok
        if process is not None:
            process_binaries.add(process["binary"])
            process_ok = note("process", process["ok"], f"{host}: failure native process not clean") and process_ok
        failure_ok = note("failure", ok, f"{host}: failure fallback checks failed") and failure_ok
        controls[f"{host}.failure_fallback"] = {
            "matches_baseline": failure_trace == base_trace,
            "failed_indices": sorted(fail_indices),
            "callback_count": callback_count,
            "duplicate_callback": duplicate_callback,
            "diagnostics": dd,
            "transport": transport,
        }

    cross_host_traces_equal: dict[str, bool] = {}
    for scenario_name in ("baseline", "delegated", "disabled", "failure_fallback"):
        reference = hosts["node"]["scenarios"][scenario_name]["trace"]
        equal = all(
            hosts[host]["scenarios"][scenario_name]["trace"] == reference
            for host in host_names
        )
        cross_host_traces_equal[scenario_name] = equal
        if not equal:
            failures.append(f"cross-host trace mismatch in scenario {scenario_name}")

    same_binary = (
        process_binaries == {str(binary)}
        and len(process_binaries) == 1
    )
    if not same_binary:
        failures.append(
            f"hosts did not all use the same binary: {sorted(process_binaries)}"
        )

    checks = {
        "baseline_traces_valid": baseline_ok,
        "delegated_native_matches_baseline": delegated_ok,
        "disabled_fallback_before_dispatch": disabled_ok,
        "failure_fallback_without_duplicate_callback": failure_ok,
        "cross_host_scenario_traces_equal": all(cross_host_traces_equal.values()),
        "same_binary_for_all_hosts": same_binary,
        "native_processes_clean_eof": process_ok,
    }

    result = {
        "ok": not failures,
        "pilot": "M7 shared stateful browser and Node hosts over one native binary",
        "binary": {
            "path": str(binary),
            "sha256": sha256_file(binary),
            "protocol": (
                "stdin JSON lines [amount,rate]; stdout one integer line per input; "
                "persistent process until stdin EOF; initial state total=0"
            ),
        },
        "source": {
            "default": default_source,
            "path": str(source_path) if source_path is not None else None,
            "sha256": hashlib.sha256(source.encode("utf-8")).hexdigest(),
            "text": source,
        },
        "engines": {
            name: hosts[name]["engine"] for name in host_names
        },
        "inputs": {
            "count": len(INPUTS),
            "operations": INPUTS,
            "fail_indices": sorted(fail_indices),
        },
        "checks": checks,
        "cross_host_traces_equal": cross_host_traces_equal,
        "controls": controls,
        "hosts": hosts,
        "failures": failures,
    }

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(
        json.dumps(result, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )

    print(json.dumps({
        "ok": result["ok"],
        "output": str(args.output),
        "engines": result["engines"],
        "operations": len(INPUTS),
        "checks": checks,
        "failures": failures,
    }, indent=2, sort_keys=True))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as error:
        print(f"shared browser pilot failed: {error}", file=sys.stderr)
        raise
