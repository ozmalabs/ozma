// Only a completed navigation step qualifies. No timers, retries or queued cues.
export function navigationFeedback({read, attention, endpoint, now = () => performance.now()}) {
  let next = 0;
  return event => {
    if (event.isTrusted !== true || event.repeat !== false || !event.defaultPrevented ||
        !['ArrowLeft','ArrowRight','ArrowUp','ArrowDown'].includes(event.key)) return;
    const state = attention(event);
    if (state.audience !== 'solo' || state.visibility !== 'home' || state.visible !== true ||
        state.interrupted !== false || !state.from || !state.to || state.from === state.to) return;
    const time = now();
    if (!Number.isFinite(time) || time < next) return;
    const consent = read();
    for (const channel of ['tactile','sound']) {
      try {
        if (consent[channel] !== true || endpoint.allows(channel) !== true) continue;
        next = time + 250;
        endpoint[channel]();
      } catch { /* Optional outputs fail independently; focus already moved. */ }
    }
  };
}

export function browserFeedback(win) {
  let context;
  function stop() {
    const previous = context;
    context = undefined;
    if (previous && previous.state !== 'closed') previous.close().catch(() => {});
  }
  return {
    allows(channel) {
      if (win.top !== win || win.navigator.userActivation?.isActive !== true) return false;
      return channel === 'tactile' ? typeof win.navigator.vibrate === 'function' :
        channel === 'sound' && typeof win.AudioContext === 'function';
    },
    tactile() { win.navigator.vibrate(8); },
    sound() {
      context ??= new win.AudioContext();
      // Never resume or schedule on a suspended/interrupted output.
      if (context.state !== 'running') return;
      context.onstatechange = () => { if (context?.state !== 'running') stop(); };
      const length = Math.ceil(context.sampleRate * .012);
      const buffer = context.createBuffer(1,length,context.sampleRate);
      const samples = buffer.getChannelData(0);
      // A quiet, unpitched noise click with a short decay.
      for (let i=0; i<length; i++) samples[i] = (Math.random()-.5)*.06*(1-i/length)**2;
      const source = context.createBufferSource();
      source.buffer = buffer;
      source.connect(context.destination);
      source.onended = () => source.disconnect();
      source.start();
    },
    stop,
  };
}
