// Ordered by precedence, independently of the order in the source vectors.
const hints = [
  ['material', 'material', ['matte', 'luminous']],
  ['density', 'density', ['compact', 'comfortable']],
  ['typography', 'typography', ['technical', 'editorial']],
  ['shape', 'form', ['square', 'rounded']],
  ['palette', 'color', ['warm', 'cool']],
];

export function appearanceFromVibe(vibe = {}) {
  const result = {};
  for (const [key, source, choices] of hints) {
    const input = vibe?.[source];
    const words = source === 'density' ? [input] : input;
    if (!Array.isArray(words)) continue;
    const normalized = new Set(words.filter(word => typeof word === 'string')
      .map(word => word.trim().replace(/[A-Z]/g, letter => letter.toLowerCase())));
    const match = choices.find(choice => normalized.has(choice));
    if (match) result[key] = match;
  }
  return Object.keys(result).length ? result : null;
}

let nextScope = 0;

// Only the local numeric scope enters CSS. Include single-widget roots too.
function styles(scope) {
  const target = (hint, selector) => {
    const root = `[data-ozma-appearance="${scope}"][data-ozma-${hint}]`;
    return `${root}${selector}, ${root} ${selector}`;
  };
  return `@media (forced-colors: none) and (prefers-contrast: no-preference) {
    ${target('density="compact"', '.node-container')} { gap: 8px }
    ${target('density="comfortable"', '.node-container')} { gap: 16px }
    ${target('density="compact"', '.widget')} { padding: 9px; gap: 5px }
    ${target('density="comfortable"', '.widget')} { padding: 16px; gap: 9px }
    ${target('shape="square"', '.widget')} { border-radius: 2px }
    ${target('shape="rounded"', '.widget')} { border-radius: 16px }
    ${target('typography="technical"', ':is(.node-heading,.widget-label,.widget-value)')} {
      font-family: var(--mono, monospace); font-variant-numeric: tabular-nums;
    }
    ${target('typography="editorial"', ':is(.node-heading,.widget-label,.widget-value)')} {
      font-family: Georgia, serif; text-transform: none; letter-spacing: normal;
    }
    ${target('palette="warm"', '.widget')} { --ozma-tint: #ffb470 }
    ${target('palette="cool"', '.widget')} { --ozma-tint: #80ccff }
    ${target('palette', '.widget:not(:hover,:focus-within,.value-true,.value-false)')} {
      border-top-color: var(--ozma-tint);
    }
    ${target('material="matte"', '.widget:not(:hover)')} { background-image: none }
    ${target('material="luminous"', '.widget:not(:focus-within)')} {
      box-shadow: 0 0 16px color-mix(in srgb, var(--ozma-tint, #adcaff) 16%, transparent);
    }
  }`;
}

export function applyAppearance(root, appearance, options = {}) {
  const previous = new Map();
  function set(name, value) {
    previous.set(name, root.getAttribute(name));
    root.setAttribute(name, value);
  }
  for (const [key, , choices] of hints) {
    const value = appearance?.[key];
    if (choices.includes(value)) set(`data-ozma-${key}`, value);
  }
  let sheet;
  const doc = root.ownerDocument;
  if (previous.size && !options.explicitTheme && doc?.head) {
    const scope = ++nextScope;
    set('data-ozma-appearance', String(scope));
    sheet = doc.createElement('style');
    sheet.textContent = styles(scope);
    doc.head.append(sheet);
  }
  return () => {
    sheet?.remove();
    for (const [name, value] of previous) {
      if (value == null) root.removeAttribute(name);
      else root.setAttribute(name, value);
    }
    previous.clear();
  };
}
