// Host supplies an explicitly selected, synchronous capture source. No device
// discovery, fallback, buffering or network transport lives in this adapter.
export function bindPushToTalk({button, status, source, route, policy, send,
  timeoutMs = 10000, clock = globalThis.performance, timers = globalThis,
  windowTarget = globalThis.window, documentTarget = globalThis.document}) {
  if (!Number.isFinite(timeoutMs) || timeoutMs <= 0) throw new RangeError('timeoutMs');
  const {sourceId, speakerId, echoReference} = route;
  let active = null, disposed = false;
  const unsubscribe = [];
  function indicate(reason) {
    button.setAttribute('aria-pressed', String(!!active));
    status.textContent = active ? `Listening: ${sourceId}` : `Capture off: ${reason}`;
  }
  function currentPolicy() {
    try { return policy(); } catch { return null; }
  }
  function blocked(p) {
    if (!p || !Number.isFinite(p.expiresAt)) return 'denied';
    if (!sourceId || source.id !== sourceId || source.connected !== true) return 'disconnected';
    if (source.muted !== false || p.muted !== false) return 'muted';
    if (p.sourceId !== sourceId || p.granted !== true || p.consent !== true ||
        !(clock.now() < p.expiresAt)) return 'denied';
    if (p.focused !== true || documentTarget.hidden) return 'focus lost';
    if (!speakerId || p.speakerId !== speakerId || p.echoReference !== echoReference ||
        (p.playing !== false && !echoReference)) return 'echo route unavailable';
    return null;
  }
  function stop(reason = 'released') {
    const session = active;
    active = null; // Close the gate before teardown (including synchronous final frames).
    if (session) {
      timers.clearTimeout(session.timer);
      try { session.close?.(); } finally { indicate(reason); }
    }
  }
  function arm(session, deadline) {
    session.deadline = deadline;
    session.timer = timers.setTimeout(() => {
      if (active === session) stop('timeout');
    }, deadline - clock.now());
  }
  function check() {
    if (!active) return false;
    const p = currentPolicy();
    const reason = blocked(p) || (clock.now() >= active.deadline && 'timeout');
    if (reason) stop(reason);
    else if (p.expiresAt < active.deadline) {
      timers.clearTimeout(active.timer);
      arm(active, p.expiresAt);
    }
    return !!active;
  }
  function press(gesture) {
    if (disposed || active) return;
    const p = currentPolicy();
    const reason = blocked(p);
    if (reason) return indicate(reason);
    const deadline = Math.min(clock.now() + timeoutMs, p.expiresAt);
    const session = active = {gesture, deadline};
    indicate();
    arm(session, deadline);
    try {
      const close = source.start({sourceId, speakerId, echoReference}, frame => {
        if (active !== session || !check()) return;
        if (frame.overlap) return stop('overlapping speakers');
        if (frame.speech === true) send(frame, {sourceId, speakerId, echoReference});
      });
      if (active === session) session.close = close;
      else close();
    } catch (error) {
      stop('unavailable');
      throw error;
    }
  }
  function release(gesture) {
    if (active?.gesture === gesture) stop();
  }
  function on(target, event, handler) {
    target.addEventListener(event, handler);
    unsubscribe.push(() => target.removeEventListener(event, handler));
  }
  on(button, 'pointerdown', e => {
    if (e.button !== 0 || active) return;
    button.setPointerCapture(e.pointerId);
    press(e.pointerId);
  });
  for (const event of ['pointerup', 'pointercancel', 'lostpointercapture'])
    on(button, event, e => release(e.pointerId));
  for (const event of ['keydown', 'keyup']) on(button, event, e => {
    if (e.key !== ' ' && e.key !== 'Enter') return;
    e.preventDefault();
    if (event === 'keyup') release(e.key);
    else if (!e.repeat) press(e.key);
  });
  for (const target of [button, windowTarget]) on(target, 'blur', () => stop('focus lost'));
  on(windowTarget, 'pagehide', () => stop('hidden'));
  on(documentTarget, 'visibilitychange', check);
  on(source, 'change', check);
  indicate('idle');
  // Host must signal policy changes immediately. Every frame also checks policy.
  return {policyChanged: check, dispose() {
    disposed = true;
    for (const remove of unsubscribe.splice(0)) remove();
    stop('closed');
  }};
}
