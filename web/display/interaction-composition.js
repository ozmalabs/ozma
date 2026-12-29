import { activityArt, mediaArt } from './activity-art.js';

// The feature is a sibling: it never participates in grid placement or navigation.
let nextScope = 0;

function styles(scope) {
  const panel = `[data-ozma-feature="${scope}"]`;
  return `
    ${panel} {
      --feature-accent: var(--accent);
      position: relative;
      display: grid; align-content: center; gap: .35rem;
      grid-template-columns: minmax(0, 1fr);
      margin-bottom: 1rem; padding: clamp(1rem, 3vw, 2.25rem);
      border: 1px solid var(--border); border-inline-start: 4px solid var(--feature-accent);
      border-radius: var(--radius); background: var(--bg-panel); color: var(--text);
      overflow: hidden; pointer-events: none; user-select: none;
    }
    ${panel} > div { overflow: hidden; white-space: nowrap; text-overflow: ellipsis }
    ${panel} :is(.activity-art,.ozma-media) { display: none; position: absolute }
    ${panel} .ozma-feature-title {
      font-size: clamp(1.5rem, 3.5vw, 3rem); font-weight: 700; letter-spacing: -.025em;
      line-height: 1.15; height: 1.15em;
    }
    ${panel} .ozma-feature-detail {
      font-size: clamp(1rem, 1.6vw, 1.375rem); font-variant-numeric: tabular-nums;
      line-height: 1.4; height: 1.4em; color: var(--text-muted);
    }
    @media (forced-colors: none) and (prefers-contrast: no-preference) {
      ${panel}[data-motif] > div { max-width: 60% }
      ${panel}[data-motif] .activity-art {
        display: block; inset: 3% 2% 3% auto; width: 38%;
        --base: var(--bg-panel); --light: var(--feature-accent);
        --sun: color-mix(in srgb, var(--light), var(--text));
        --haze: color-mix(in srgb, var(--light) 60%, var(--base));
        --middle: color-mix(in srgb, var(--light) 35%, var(--base));
        background: radial-gradient(ellipse, color-mix(in srgb, var(--light) 15%, transparent), transparent 70%);
      }
      ${panel} .activity-art svg { display: block; width: 100%; height: 100% }
      ${panel}[data-palette="warm"] { --feature-accent: #ffb470 }
      ${panel}[data-palette="cool"] { --feature-accent: #80ccff }
      ${panel}[data-shape="square"] { border-radius: 2px }
      ${panel}[data-shape="rounded"] { border-radius: 16px }
      ${panel}[data-density="compact"] { padding-block: 1rem }
      ${panel}[data-typography="technical"] { font-family: var(--mono, monospace) }
      ${panel}[data-typography="editorial"] { font-family: Georgia, serif }
      ${panel}[data-material="matte"] { background-color: var(--bg-panel-2) }
      ${panel}[data-material="luminous"] {
        background-image: radial-gradient(ellipse at 95% 0%,
          color-mix(in srgb, var(--feature-accent) 24%, transparent), transparent 70%);
        box-shadow: inset 0 1px color-mix(in srgb, var(--feature-accent) 35%, transparent);
      }
      ${panel}[data-media-art] {
        --feature-accent: var(--media-accent, var(--accent)); isolation: isolate;
        background-image: radial-gradient(ellipse at 78% 50%,
          color-mix(in srgb, var(--feature-accent) 42%, transparent), transparent 78%);
      }
      ${panel}[data-media-art] .activity-art { display: none }
      ${panel}[data-media-art] > div { max-width: 58% }
      ${panel}[data-media-art] .ozma-feature-detail {
        color: color-mix(in srgb, var(--text) 80%, var(--feature-accent));
      }
      ${panel}[data-media-art] .ozma-media {
        display: block; z-index: -1; right: 19%; top: 50%; transform: translate(50%,-50%);
        height: 85%; max-width: 35%; object-fit: contain; border-radius: .4rem;
        box-shadow: 0 .5rem 1.6rem #0005, 0 0 0 1px #ffffff30;
      }
      ${panel}[data-media-art=backdrop] .ozma-media {
        inset: 0 0 0 auto; transform: none; height: 100%; width: 62%; max-width: none;
        object-fit: cover; box-shadow: none; border-radius: 0;
        mask-image: linear-gradient(90deg, transparent 5%, #000 60%);
      }
    }`;
}

export function mountFeature(root, { startActionId, appearance, reveal, motifs, media, resolvePreview, readings, fieldByKey, values } = {}) {
  const selector = '.widget.has-action';
  const cards = root.matches(selector) ? [root] : Array.from(root.querySelectorAll(selector));
  if (!cards.length) return null;

  const doc = root.ownerDocument;
  // Focus may already have moved while the optional module was loading.
  let current = cards.find(card => card.contains(doc.activeElement)) ??
    cards.find(card => card.dataset.actionId === String(startActionId)) ?? cards[0];
  const panel = doc.createElement('div');
  panel.className = 'ozma-feature';
  panel.setAttribute('aria-hidden', 'true');
  panel.setAttribute('role', 'presentation');
  panel.dataset.ozmaFeature = String(++nextScope);
  for (const [key, choices] of Object.entries({
    material: ['matte', 'luminous'], palette: ['warm', 'cool'], shape: ['square', 'rounded'],
    density: ['compact', 'comfortable'], typography: ['technical', 'editorial'],
  })) {
    if (choices.includes(appearance?.[key])) panel.dataset[key] = appearance[key];
  }
  const sheet = doc.createElement('style');
  sheet.textContent = styles(panel.dataset.ozmaFeature);
  const title = doc.createElement('div');
  const detail = doc.createElement('div');
  title.className = 'ozma-feature-title';
  detail.className = 'ozma-feature-detail';
  const art = doc.createElement('span');
  art.className = 'activity-art';
  panel.append(title, detail, art);
  const illustrate = activityArt(panel, art, motifs);
  const preview = mediaArt(panel, refresh, resolvePreview);
  let described;

  function refresh() {
    const id = current?.dataset.actionId;
    const decimal = /^(0|[1-9]\d*)$/.test(id);
    const caption = preview(media, decimal ? id : null);
    const hint = readings && !Array.isArray(readings) && decimal && Object.hasOwn(readings, id)
      ? readings[id] : null;
    const field = typeof hint?.field === 'string' && hint.field.trim() && Object.keys(hint).length===2
      ? fieldByKey?.get(hint.field) : null;
    const reading = illustrate(id, hint?.kind, field?.type === 'uint' ? values?.get(field.id) : undefined);
    // The preview is decorative; expose its extra information on the action.
    const extra = [reading, caption].filter(Boolean).join(' · ');
    if (described && (described !== current || !extra)) {
      described.removeAttribute('aria-description');
      described = null;
    }
    if (extra && current.getAttribute('aria-description') !== extra) {
      current.setAttribute('aria-description', extra);
      described = current;
    }
    const label = current?.querySelector('.widget-label')?.textContent.trim() || '';
    const value = current?.querySelector(
      '.widget-value, .gauge-host text:last-of-type, .ozma-sparkline-value, .ozma-chart-last-value, .ozma-vu-value',
    )?.textContent.trim() || '';
    const instrument = appearance?.hierarchy === 'instrument' && reading;
    const heading = instrument || label || value;
    const description = [instrument ? label : reading, value === heading || value === label ? '' : value, caption]
      .filter(Boolean).join(' · ');
    if (title.textContent !== heading) title.textContent = heading;
    if (detail.textContent !== description) detail.textContent = description;
  }

  function onFocus(event) {
    const card = event.target.closest(selector);
    if (!card || card === current) return;
    current = card;
    refresh();
    reveal?.(title);
  }

  refresh();
  doc.head.append(sheet);
  root.before(panel);
  root.addEventListener('focusin', onFocus);
  return {
    refresh,
    // Only expose an already-visible procedural illustration for the exact
    // focused control. No media bytes, arbitrary SVG or catalogue lookups.
    instrument(card, motif) {
      if (card !== current || panel.dataset.motif !== motif || !art.getClientRects().length) return;
      const rect = art.getBoundingClientRect();
      if (!rect.width || !rect.height) return;
      const style = doc.defaultView.getComputedStyle(art);
      return {rect, element:art, level:panel.dataset.level === undefined ? undefined : Number(panel.dataset.level),
        colors:['--base','--light','--sun','--haze'].map(k=>[k,style.getPropertyValue(k)])};
    },
    dispose() {
      root.removeEventListener('focusin', onFocus);
      current = null;
      refresh();
      panel.remove();
      sheet.remove();
    },
  };
}
