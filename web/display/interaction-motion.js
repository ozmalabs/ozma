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

const validBox = box => box && [box.left, box.top, box.width, box.height].every(Number.isFinite)
  && box.width > 0 && box.height > 0;
const bounds = box => [box.left, box.top, box.width, box.height];
const motif = box => [box.left + box.width/2, box.top + box.height/2, Math.min(box.width, box.height)];

// Linear WAAPI segments let us sample the exact displayed pose and tangent at
// interruption, even when the compositor skipped frames. Carry momentum briefly
// through a reversal; limit excursions for very small or nearby destinations.
function trajectory(start, end, previous, duration) {
  const steps = 32;
  const points = Array.from({length: steps + 1}, (_, i) => {
    const t = i / steps;
    return end.map((goal, k) => {
      const initial = previous?.pose[k] ?? start[k];
      const delta = goal - initial;
      const limit = Math.min(3 * Math.abs(delta) + 48, k < 2 ? Infinity : initial * 4);
      const tangent = Math.max(-limit, Math.min(limit, (previous?.velocity[k] ?? 0) * duration));
      if (previous && i === 1) return initial + tangent * t;
      return initial + delta * t*t*(3-2*t) + tangent * t*(1-t)**5;
    });
  });
  return { points, sample(ms) {
    const u = Math.max(0, Math.min(steps, ms * steps / duration));
    const i = Math.min(steps-1, Math.floor(u));
    const diff = points[i+1].map((v,k) => v - points[i][k]);
    return { pose: points[i].map((v,k) => v + diff[k]*(u-i)),
      velocity: diff.map(d => u === steps ? 0 : d * steps / duration) };
  }};
}

export function createMotion({ mode = 'fluid', reducedMotion = false, durations } = {}) {
  if (mode !== 'fluid' || reducedMotion) return { respond() {}, dispose() {} };

  const page = globalThis.document;
  const view = page?.defaultView ?? globalThis.window ?? globalThis;
  const preference = view.matchMedia?.('(prefers-reduced-motion: reduce)');
  const active = new Map();
  const illustrations = new WeakMap();
  let flight, handoff, frame, lastFrame, busyUntil = 0;
  const now = () => view.performance?.now() ?? Date.now();
  let disposed = false;

  function stop() {
    flight?.cancel();
    handoff = undefined;
    if (frame != null) view.cancelAnimationFrame(frame);
    frame = undefined;
    for (const animation of active.values()) animation.cancel();
    active.clear();
  }

  function suspended() {
    return disposed || preference?.matches || page?.hidden || page?.visibilityState === 'hidden' || now() < busyUntil;
  }

  // Only monitor while animating. A missed run of frames yields to the still
  // treatment, including subsequent feedback during the recovery interval.
  function monitor() {
    if (frame != null || !view.requestAnimationFrame) return;
    lastFrame = now();
    function tick() {
      frame = undefined;
      if (!flight && !active.size) return;
      const time = now();
      if (time - lastFrame > 80 && (flight?.running() ||
          [...active.values()].some(a => a.playState !== 'paused'))) {
        busyUntil = time + 500;
        stop();
        return;
      }
      lastFrame = time;
      frame = view.requestAnimationFrame(tick);
    }
    frame = view.requestAnimationFrame(tick);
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
    monitor();
    const release = () => {
      if (active.get(element) === animation) active.delete(element);
    };
    animation.onfinish = animation.oncancel = release;
  }

  // Animate a presentation-only shell. The real controls retain their final
  // layout, focus and hit targets, including during rapid reopen and resize.
  function surface(dialog, from, to, closing = false, artwork) {
    flight?.interrupt();
    // Both callers cancel synchronously before closing; media options may
    // also await a short local lookup before reopening the same dialog.
    const snapshot = handoff?.get(dialog);
    const prior = snapshot && now() - snapshot.time < 120 ? snapshot : undefined;
    handoff = undefined;
    const host = closing ? page?.body : dialog;
    const kind = closing ? 'settle' : 'reveal';
    const duration = Math.min(300, durations?.[kind] ?? responses.get(kind).duration);
    if (suspended() || !(duration > 0) || !validBox(from) || !validBox(to) ||
        !host?.ownerDocument?.createElement) return;
    const shell = host.ownerDocument.createElement('div');
    if (!shell.animate) return;
    shell.className = 'ozma-expansion';
    shell.setAttribute('aria-hidden','true');
    shell.inert = true;
    // Fixed position is relative to the viewport in both the top layer and body.
    const style = view.getComputedStyle(dialog);
    Object.assign(shell.style, {position:'fixed',boxSizing:'border-box',pointerEvents:'none',transformOrigin:'0 0',
      zIndex:closing?'2147483646':'-1',borderRadius:style.borderRadius,border:style.border,
      background:style.background,boxShadow:style.boxShadow,
      left:`${to.left}px`,top:`${to.top}px`,width:`${to.width}px`,height:`${to.height}px`});
    const small = [...bounds(from), closing ? 0 : .75, 0];
    const full = [...bounds(to), 1, 1];
    const path = trajectory(closing ? full : small, closing ? small : full, prior?.shell, duration);
    const shadow = style.boxShadow;
    const timing = {duration, easing:'linear'};
    const scrollX=view.scrollX, scrollY=view.scrollY;
    const onScroll=()=>{if(view.scrollX!==scrollX || view.scrollY!==scrollY) cancel();};
    let animation, artPath, artAnimation;
    const interrupt = () => {
      if (flight?.cancel !== cancel) return;
      handoff = new WeakMap([[dialog, {time:now(), shell:path.sample(animation.currentTime ?? 0),
        art:artPath?.sample(artAnimation.currentTime ?? 0)}]]);
      cancel();
    };
    const input = event => {
      // Button activation follows pointerup; keep the flight live until the
      // caller actually closes or reopens, even for a long press.
      if (event.type === 'pointerdown' && event.target?.closest?.('button')) return;
      if (event.type === 'pointerdown' || ['Escape','Enter',' '].includes(event.key)) interrupt();
      else cancel();
    };
    const cancel = () => {
      if (flight?.cancel !== cancel) return;
      flight = undefined;
      view.removeEventListener?.('resize',cancel);
      view.removeEventListener?.('scroll',onScroll);
      page.removeEventListener('pointerdown',input,true);
      page.removeEventListener('keydown',input,true);
      artAnimation?.cancel();
      animation?.cancel();
      shell.remove();
      if (!closing) {
        host.removeAttribute('data-expanding');
        backing?.cancel();
      }
    };
    let backing;
    flight = {cancel, interrupt, running:()=>animation?.playState !== 'paused'};
    try {
      if (!closing) {
        // Retain the resting material behind fully opaque, live controls.
        const base = {backgroundColor:style.backgroundColor, backgroundImage:style.backgroundImage};
        host.setAttribute('data-expanding','');
        backing = host.animate([base,base],timing);
      }
      host.prepend(shell);
      animation = shell.animate(path.points.map(([x,y,w,h,alpha,lift]) => ({
        transform:`translate(${x-to.left}px,${y-to.top}px) scale(${w/to.width},${h/to.height})`,
        opacity:Math.max(0,Math.min(1,alpha)),
        boxShadow:shadow === 'none' ? 'none' : `0 ${8+20*lift}px ${16+56*lift}px rgba(0,0,0,${.18+.32*lift})`,
      })),timing);
      animation.onfinish = animation.oncancel = cancel;
      if (closing) artwork = illustrations.get(dialog);
      else if (artwork) illustrations.set(dialog,artwork);
      else illustrations.delete(dialog);
      const origin = closing ? artwork?.source?.getBoundingClientRect() : artwork?.origin;
      const target = artwork?.element?.getBoundingClientRect();
      if (validBox(origin) && validBox(target)) {
        const start = motif(closing ? target : origin);
        const end = motif(closing ? origin : target);
        artPath = trajectory(start,end,prior?.art,duration);
        const element = closing ? artwork.source : artwork.element;
        artAnimation = element.animate(artPath.points.map(([x,y,size]) => ({
          transform:`translate(${x-end[0]}px,${y-end[1]}px) scale(${size/end[2]})`,
        })),timing);
      }
      view.addEventListener?.('resize',cancel);
      view.addEventListener?.('scroll',onScroll);
      page.addEventListener('pointerdown',input,true);
      page.addEventListener('keydown',input,true);
      monitor();
      return interrupt;
    } catch { cancel(); }
  }

  function dispose() {
    if (disposed) return;
    disposed = true;
    page?.removeEventListener('visibilitychange', onChange);
    if (preference?.removeEventListener) preference.removeEventListener('change', onChange);
    else preference?.removeListener?.(onChange);
    stop();
  }

  return { respond, surface, dispose };
}
