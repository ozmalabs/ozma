'use strict';

// Browser-side host code. The pure region is windowRemaining(...) from
// window_remaining.js. Native delegation only replaces that region; DOM
// updates, ordering and callback emission stay in the browser.
(function () {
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
  };

  function snapshotDom() {
    const output = document.getElementById('window-output');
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

    const output = document.getElementById('window-output');
    output.textContent = String(value);
    output.dataset.value = String(value);

    const li = document.createElement('li');
    li.textContent = String(value);
    li.dataset.seq = String(seq);
    li.dataset.op = String(opIndex);
    li.dataset.value = String(value);
    document.getElementById('callback-log').appendChild(li);
  }

  function computeLocal(args) {
    return windowRemaining(args[0], args[1], args[2]);
  }

  async function computeWindow(op, opIndex) {
    const args = [op.offset, op.count, op.total];
    if (state.delegateEnabled && typeof window.ozmaNativeCompute === 'function') {
      state.bindingAttempts += 1;
      try {
        const reply = await window.ozmaNativeCompute({
          operation: 'windowRemaining',
          opIndex: opIndex,
          args: args,
        });
        if (!Number.isSafeInteger(reply)) {
          throw new Error('native result is not a safe integer: ' + String(reply));
        }
        state.nativeSuccess += 1;
        return { value: reply, source: 'native' };
      } catch (error) {
        state.errors.push(String(error && error.message ? error.message : error));
        state.fallbackCalls += 1;
        const value = computeLocal(args);
        if (!Number.isSafeInteger(value)) {
          throw new Error('fallback non-safe-integer result: ' + String(value));
        }
        return { value: value, source: 'fallback' };
      }
    }

    state.localCalls += 1;
    const value = computeLocal(args);
    if (!Number.isSafeInteger(value)) {
      throw new Error('local non-safe-integer result: ' + String(value));
    }
    return { value: value, source: 'local' };
  }

  async function runOperations(operations) {
    for (let i = 0; i < operations.length; i += 1) {
      const computed = await computeWindow(operations[i], i);
      // The only callback for this operation. Native failure is handled above
      // before this point so a rejected binding cannot emit a second callback.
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

  window.__browserPilot = {
    configure(options) {
      state.delegateEnabled = Boolean(options && options.delegateEnabled);
      state.callbacks = [];
      state.callbacksEmitted = 0;
      state.sources = [];
      state.bindingAttempts = 0;
      state.nativeSuccess = 0;
      state.fallbackCalls = 0;
      state.localCalls = 0;
      state.errors = [];
      document.getElementById('window-output').textContent = '';
      document.getElementById('window-output').dataset.value = '';
      while (document.getElementById('callback-log').firstChild) {
        document.getElementById('callback-log').removeChild(
          document.getElementById('callback-log').firstChild
        );
      }
    },
    runOperations,
  };
})();
