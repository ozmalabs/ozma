// Transient feedback only. The caller owns focus, input and the resting CSS.
const responses = new Map([
  ['focus',  { scale: '1.025', duration: 160 }],
  ['press',  { scale: '0.965', duration: 120 }],
  ['reveal', { duration: 200 }],
  ['settle', { duration: 220 }],
]);

function choreography(kind, effect, current, opacity) {
  // Add offsets to the underlying CSS, including percentage translations.
  // Sampled poses are absolute; missing endpoints resolve to the resting CSS.
  if (kind === 'reveal') {
    if (current) return [current, {}];
    // Separate frames at time zero let opacity replace while translate adds.
    const rest = Number(opacity ?? 1);
    return [
      { offset: 0, composite: 'add', translate: '0 6px' },
      { offset: 0, opacity: Math.min(rest, Math.max(0.85, rest * 0.93)) },
      {},
    ];
  }
  if (kind === 'settle') {
    const recovery = [
      current ?? { composite: 'add', translate: '0 2px', scale: '0.99' },
      { offset: 0.45, composite: 'add', translate: '0 -0.7px', scale: '1.004' },
      { offset: 0.78, composite: 'add', translate: '0 0.2px', scale: '0.999' },
    ];
    return [...recovery.map(frame => ({ ...frame, easing: 'ease-in-out' })), {}];
  }
  return [current ?? {}, { composite: 'add', scale: effect.scale }, {}];
}

export function interactionFromVibe(motion = [], reducedMotion = false) {
  const words = new Set((Array.isArray(motion) ? motion : [])
    .filter(word => typeof word === 'string').map(word => word.trim().toLowerCase()));
  if (reducedMotion || words.has('still') || words.has('reduced')) {
    return { mode: 'still', durations: { focus: 0, press: 0, reveal: 0, settle: 0 } };
  }
  if (words.has('precise')) {
    return { mode: 'fluid', durations: { focus: 110, press: 90, reveal: 140, settle: 150 } };
  }
  if (words.has('expressive')) {
    return { mode: 'fluid', durations: { focus: 180, press: 130, reveal: 260, settle: 280 } };
  }
  if (!words.has('fluid')) return null;
  const durations = Object.fromEntries(Array.from(responses, ([kind, effect]) => [kind, effect.duration]));
  return { mode: 'fluid', durations };
}

export function createDisplayMotion(definition, { reducedMotion = false } = {}) {
  const interaction = definition?.meta?.ozma_ir?.interaction;
  const durations = interaction?.durations;
  if (reducedMotion || interaction?.mode !== 'fluid' || !durations || Array.isArray(durations)) {
    return createMotion({ mode: 'still' });
  }
  const timings = {};
  for (const kind of responses.keys()) {
    const ms = durations[kind];
    if (!Number.isInteger(ms) || ms < 0 || ms > 300) return createMotion({ mode: 'still' });
    timings[kind] = ms;
  }
  return createMotion({ durations: timings });
}

export function createMotion({ mode = 'fluid', reducedMotion = false, durations } = {}) {
  if (mode !== 'fluid' || reducedMotion) return { respond() {}, dispose() {} };

  const page = globalThis.document;
  const view = page?.defaultView ?? globalThis.window ?? globalThis;
  const preference = view.matchMedia?.('(prefers-reduced-motion: reduce)');
  const active = new Map();
  let disposed = false;

  function stop() {
    for (const animation of active.values()) animation.cancel();
    active.clear();
  }

  function suspended() {
    return disposed || preference?.matches || page?.hidden || page?.visibilityState === 'hidden';
  }

  function onChange() {
    if (suspended()) stop();
  }

  page?.addEventListener('visibilitychange', onChange);
  if (preference?.addEventListener) preference.addEventListener('change', onChange);
  else preference?.addListener?.(onChange);

  function respond(element, kind, options = {}) {
    const effect = responses.get(kind);
    if (!effect || suspended() || typeof element?.animate !== 'function') return;

    const previous = active.get(element);
    // Computed style is live: copy every animated channel before cancelling.
    const style = (previous || kind === 'reveal') && view.getComputedStyle?.(element);
    const current = previous && style ? {
      scale: style.scale, translate: style.translate, opacity: style.opacity,
    } : undefined;
    previous?.cancel();
    active.delete(element);

    const { duration = durations?.[kind] ?? effect.duration } = options;
    if (!Number.isFinite(duration) || duration <= 0) return;
    const frames = choreography(kind, effect, current, style?.opacity);
    const animation = element.animate(frames, {
      duration: Math.min(duration, 300),
      easing: kind === 'settle' ? 'linear' : 'cubic-bezier(0.2, 0, 0.2, 1)',
    });
    active.set(element, animation);
    const release = () => {
      if (active.get(element) === animation) active.delete(element);
    };
    animation.onfinish = animation.oncancel = release;
  }

  function dispose() {
    if (disposed) return;
    disposed = true;
    page?.removeEventListener('visibilitychange', onChange);
    if (preference?.removeEventListener) preference.removeEventListener('change', onChange);
    else preference?.removeListener?.(onChange);
    stop();
  }

  return { respond, dispose };
}
