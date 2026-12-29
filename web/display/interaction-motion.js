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
  const surfaces = new Set();
  let disposed = false;

  function stop() {
    for (const cancel of surfaces) cancel();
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

  // Animate a presentation-only shell. The real controls retain their final
  // layout, focus and hit targets, including during rapid reopen and resize.
  function surface(dialog, from, to, closing = false, artwork) {
    for (const cancel of surfaces) cancel();
    const host = closing ? page.body : dialog;
    const kind = closing ? 'settle' : 'reveal';
    const duration = Math.min(300, durations?.[kind] ?? responses.get(kind).duration);
    if (suspended() || !duration || !from?.width || !from.height || !to?.width || !to.height ||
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
    const dx = from.left - to.left, dy = from.top - to.top;
    const small = {transform:`translate(${dx}px,${dy}px) scale(${from.width/to.width},${from.height/to.height})`,opacity:.75};
    const full = {transform:'none',opacity:closing ? .55 : 1};
    const scrollX=view.scrollX, scrollY=view.scrollY;
    const onScroll=()=>{if(view.scrollX!==scrollX || view.scrollY!==scrollY) cancel();};
    let animation;
    const content=[];
    const cancel = () => {
      if (!surfaces.delete(cancel)) return;
      view.removeEventListener?.('resize',cancel);
      view.removeEventListener?.('scroll',onScroll);
      page.removeEventListener('pointerdown',cancel,true);
      page.removeEventListener('keydown',cancel,true);
      for (const effect of content) effect.cancel();
      animation?.cancel();
      shell.remove();
      if (!closing) host.removeAttribute('data-expanding');
    };
    surfaces.add(cancel);
    if (!closing) host.setAttribute('data-expanding','');
    host.prepend(shell);
    try {
      animation = shell.animate(closing ? [full,{...small,opacity:0}] : [small,full],
        {duration,easing:'cubic-bezier(.2,0,.2,1)'});
      animation.onfinish = animation.oncancel = cancel;
      if (!closing) {
        const target=artwork?.element.getBoundingClientRect();
        if (target?.width && target.height) {
          const {origin,element}=artwork;
          const x=origin.left+origin.width/2-target.left-target.width/2;
          const y=origin.top+origin.height/2-target.top-target.height/2;
          const scale=Math.min(origin.width/target.width,origin.height/target.height);
          content.push(element.animate([{transform:`translate(${x}px,${y}px) scale(${scale})`},
            {transform:'none'}],{duration,easing:'cubic-bezier(.2,0,.2,1)'}));
        }
        for (const child of dialog.children) {
          if (child===shell) continue;
          const carriesArt=artwork && child.contains(artwork.element);
          content.push(child.animate([{opacity:carriesArt ? .7 : 0},{opacity:1}],
            {duration:duration*.8,easing:'ease-out'}));
        }
      }
      view.addEventListener?.('resize',cancel);
      view.addEventListener?.('scroll',onScroll);
      page.addEventListener('pointerdown',cancel,true);
      page.addEventListener('keydown',cancel,true);
      return cancel;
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
