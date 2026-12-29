const prefix = 'data:image/png;base64,';
const maxBytes = 256 * 1024;

// Check the container before assigning src. Reject animated PNGs even when
// motion is enabled: these are still previews, outside playback controls.
export function stillPng(src) {
  if (typeof src !== 'string' || !src.startsWith(prefix) ||
      src.length > prefix.length + 4 * Math.ceil(maxBytes / 3)) return false;
  const payload = src.slice(prefix.length);
  if (payload.length % 4 || !/^[A-Za-z0-9+/]+={0,2}$/.test(payload)) return false;
  const bytes = atob(payload);
  if (bytes.length > maxBytes || !bytes.startsWith('\x89PNG\r\n\x1a\n\0\0\0\rIHDR')) return false;
  const uint = i => ((bytes.charCodeAt(i) * 256 + bytes.charCodeAt(i+1)) * 256 +
    bytes.charCodeAt(i+2)) * 256 + bytes.charCodeAt(i+3);
  if (!uint(16) || !uint(20) || uint(16)>640 || uint(20)>360 ||
      bytes.slice(24,29)!=='\x08\x02\0\0\0') return false;
  let hasData = false;
  for (let i = 8; i + 12 <= bytes.length; i += uint(i) + 12) {
    const chunk = bytes.slice(i + 4, i + 8);
    if (chunk === 'acTL' || chunk === 'tRNS') return false;
    if (chunk === 'IDAT' && uint(i)) hasData = true;
    if (chunk === 'IEND') return hasData && i + 12 === bytes.length && uint(i) === 0;
  }
  return false;
}

export function previewSource(bytes) {
  if (!(bytes instanceof Uint8Array) || bytes.length > maxBytes) return null;
  let binary = '';
  for (let i=0;i<bytes.length;i+=8192) binary+=String.fromCharCode(...bytes.subarray(i,i+8192));
  const src=prefix+btoa(binary);
  return stillPng(src) ? src : null;
}

// Only the selected action gets an image. Never put the supplied string into
// markup, a stylesheet, or a URL resolver. Publish caption and palette together
// with the decoded pixels; stale completions cannot update a reused host.
export function mediaArt(host, refresh, resolvePreview) {
  let selected, image, caption = '';
  return (entries, key) => {
    const entry = key != null && entries && typeof entries === 'object' && !Array.isArray(entries)
      && Object.hasOwn(entries, key) ? entries[key] : null;
    const {artwork, asset, role, accent, caption: text} = entry ?? {};
    if (selected && selected.key === key && selected.asset === asset && selected.artwork === artwork && selected.role === role &&
        selected.accent === accent && selected.text === text) return caption;
    selected = {key, artwork, asset, role, accent, text};
    caption = '';
    if (image) {
      image.remove();
      image.removeAttribute('src');
      image = null;
      delete host.dataset.mediaArt;
      host.style.removeProperty('--media-accent');
    }
    if (!['backdrop','cover','poster','thumbnail'].includes(role)) return '';
    if (asset !== undefined) {
      if (artwork !== undefined || typeof asset !== 'string' || !/^[a-f0-9]{64}$/.test(asset) ||
          typeof resolvePreview !== 'function') return '';
    } else if (!stillPng(artwork)) return '';
    const candidate = host.ownerDocument.createElement('img');
    if (!candidate.decode) return '';
    image = candidate;
    candidate.alt = '';
    candidate.className = 'ozma-media';
    async function load() {
      const src = asset === undefined ? artwork : previewSource(await resolvePreview(asset));
      if (!src || image !== candidate) return;
      candidate.src = src;
      await candidate.decode();
      if (image !== candidate) return;
      if (typeof accent === 'string' && /^#[\da-f]{6}$/i.test(accent)) host.style.setProperty('--media-accent', accent);
      caption = typeof text === 'string' ? text.trim().slice(0, 120) : '';
      host.append(candidate);
      host.dataset.mediaArt = role;
      refresh();
    }
    load().catch(() => {
      if (image === candidate) candidate.removeAttribute('src');
    });
    return '';
  };
}

// Small cut-paper scenes. All geometry and paint references are local;
// only a validated percentage can vary the geometry. Labels stay outside SVG.
let sequence = 0;
const repeat = (count, draw) => Array.from({ length: count }, (_, i) => draw(i)).join('');
const ink = 'var(--base)', light = 'var(--light)', sun = 'var(--sun)';

function record(x, y, r, paint) {
  return `<g transform="translate(${x} ${y})">
    <circle r="${r}" fill="${ink}" stroke="${light}" stroke-width="2"/>
    ${repeat(6, i => `<circle r="${r * (.46 + i * .085)}" fill="none" stroke="${light}" opacity=".35"/>`)}
    <circle r="${r * .36}" fill="${paint}"/><circle r="${r * .07}" fill="${ink}"/>
  </g>`;
}

const scenes = {
  cinema: paint => `
    <path d="M217 103 458 5V198L217 136Z" fill="${paint}" opacity=".6"/>
    ${repeat(8, i => `<circle cx="${281 + i * 21}" cy="${77 + i * i * 13 % 64}" r="${1 + i % 3}" fill="${sun}"/>`)}
    <path d="M103 199 145 146 189 199M145 146V199" fill="none" stroke="${light}" stroke-width="7"/>
    <path d="M189 105 228 90V147L189 132Z" fill="${ink}" stroke="${light}" stroke-width="3"/>
    <rect x="84" y="83" width="112" height="73" rx="15" fill="${paint}"/>
    <path d="M100 133H172" stroke="${ink}" stroke-width="5"/>
    ${[108,178].map(x => `<g transform="translate(${x} 62)">
      <circle r="35" fill="${ink}" stroke="${light}" stroke-width="3"/>
      ${repeat(5, i => `<circle transform="rotate(${72*i})" cy="-20" r="8" fill="${paint}"/>`)}
      <circle r="4" fill="${sun}"/></g>`).join('')}`,

  audio: paint => `
    ${repeat(10, i => `<path d="M0 ${107+i*4} Q80 ${-20+i*14} 180 110 T345 ${90+i*5} T490 108"
      fill="none" stroke="${light}" stroke-width="2" opacity=".45"/>`)}
    ${record(225,110,94,paint)}
    <path d="M225 110 160 42Q178 24 202 20ZM225 110 290 178Q272 196 248 200Z" fill="${sun}" opacity=".14"/>
    <circle cx="336" cy="48" r="19" fill="${ink}" stroke="${light}" stroke-width="3"/>
    <path d="M336 48V126L292 158" stroke="${sun}" stroke-width="7" fill="none"/>
    <path d="M303 150 281 166" stroke="${light}" stroke-width="14"/>`,

  workspace: (paint, level) => `
    <path d="M35 183H438" stroke="${light}" stroke-width="4"/>
    <path d="M205 126H246L251 175H275V182H176V175H200Z" fill="${light}"/>
    <rect x="116" y="30" width="220" height="120" rx="10" fill="${ink}" stroke="${light}" stroke-width="3"/>
    <path d="M124 38H328V138H124Z" fill="${paint}"/>
    ${level === undefined ? `<circle cx="264" cy="81" r="26" fill="${sun}"/>
    <path d="M124 98Q160 71 220 104T328 84V138H124Z" fill="var(--middle)"/>
    <path d="M124 120Q167 139 235 110T328 119V138H124Z" fill="${ink}"/>` : `
    <rect x="137" y="72" width="178" height="32" rx="5" fill="${ink}"/>
    <rect x="141" y="76" width="${170 * level / 100}" height="24" fill="${sun}"/>`}
    <path d="M76 155Q29 142 38 103Q79 114 76 155Q64 105 96 83Q111 124 76 155Z" fill="${light}"/>
    <path d="M52 146H102L95 181H59Z" fill="${paint}"/>
    <circle cx="389" cy="154" r="15" fill="none" stroke="${light}" stroke-width="6"/>
    <path d="M346 132H389V168Q389 182 375 182H360Q346 182 346 168Z" fill="${paint}"/>`,

  lighting: (paint, level) => repeat(3, i => {
    const x = [111,230,349][i], y = [68,118,48][i];
    return `<g transform="translate(${x} ${y})">
      <path d="M0 -130V0" stroke="${light}" stroke-width="3"/>
      ${level === undefined ? `<path d="M-48 0 -104 173H104L48 0Z" fill="${paint}" opacity=".22"/>
      <circle r="21" fill="${sun}"/>` : `
      <path d="M-48 0 -104 173H104L48 0Z" transform="scale(1 ${level / 100})" fill="${paint}" opacity="${level / 180}"/>
      <circle r="21" fill="${ink}" stroke="${light}"/><circle r="${21 * level / 100}" fill="${sun}"/>`}
      <path d="M-50 0A50 50 0 0 1 50 0Z" fill="${paint}"/>
      <path d="M-50 0H50" stroke="${sun}" stroke-width="4"/>
    </g>`;
  }),

  play: paint => `
    ${repeat(3, i => `<ellipse cx="230" cy="110" rx="${167+i*24}" ry="${55+i*13}" transform="rotate(-12 230 110)" fill="none" stroke="${light}" opacity=".38"/>`)}
    <g transform="rotate(-9 230 110)">
      <path d="M171 45H289Q331 45 341 94L354 150Q362 205 318 185L276 147H184L142 185Q98 205 106 150L119 94Q129 45 171 45Z" fill="${paint}" stroke="${sun}" stroke-width="3"/>
      <path d="M166 72V120M142 96H190" stroke="${ink}" stroke-width="16"/>
      ${repeat(4, i => `<circle transform="rotate(${90*i} 293 96)" cx="293" cy="76" r="9" fill="${ink}"/>`)}
      <circle cx="207" cy="125" r="12" fill="${ink}"/><circle cx="253" cy="125" r="12" fill="${ink}"/>
    </g>`,

  time: (paint, level) => `
    ${repeat(7, i => `<circle cx="230" cy="110" r="${86+i*17}" stroke="${light}" fill="none" opacity="${.42-i*.06}"/>`)}
    <path d="M168 26C168 93 212 90 212 110S168 127 168 194H292C292 127 248 130 248 110S292 93 292 26Z" fill="${ink}" stroke="${light}" stroke-width="3"/>
    ${level === undefined ? `<path d="M185 65H275Q270 77 230 104Q190 77 185 65ZM177 186Q230 136 283 186Z" fill="${paint}"/>
    <path d="M230 104V167" stroke="${sun}" stroke-dasharray="3 5" stroke-width="3"/>` : sand(level)}
    <path d="M156 26H304M156 194H304" stroke="${sun}" stroke-width="9" stroke-linecap="round"/>`,
};

function sand(level) {
  // Similar triangles: scale both dimensions by sqrt(area fraction).
  const top = Math.sqrt(level / 100);
  const bottom = Math.sqrt(1 - level / 100);
  return `<path transform="translate(230 105) scale(${top})" d="M0 0L-53 -70H53Z" fill="${sun}"/>
    <path transform="translate(230 185) scale(${bottom})" d="M-53 0L0 -70L53 0Z" fill="${light}"/>`;
}

const kinds = { time: 'remaining', lighting: 'brightness', workspace: 'progress' };

export function activityArt(host, layer, motifs) {
  const id = `ozma-paint-${++sequence}`;
  delete host.dataset.motif;
  delete host.dataset.level;
  let previous;
  return (key, kind, value) => {
    const name = key != null && motifs && Object.hasOwn(motifs, key) ? motifs[key] : null;
    const motif = typeof name === 'string' && Object.hasOwn(scenes, name) ? name : undefined;
    const level = kind && kinds[motif] === kind && Number.isInteger(value) && value >= 0 && value <= 100
      ? value : undefined;
    const label = level === undefined ? '' : `${kind[0].toUpperCase()}${kind.slice(1)}: ${level}%`;
    if (host.dataset.motif === motif && previous === level) return label;
    previous = level;
    if (level === undefined) delete host.dataset.level;
    else host.dataset.level = String(level);
    if (!motif) {
      delete host.dataset.motif;
      layer.replaceChildren();
      return label;
    }
    host.dataset.motif = motif;
    layer.innerHTML = `<svg viewBox="0 0 460 220" aria-hidden="true" focusable="false">
      <defs><linearGradient id="${id}" x2=".35" y2="1">
        <stop stop-color="${sun}"/><stop offset=".48" stop-color="${light}"/>
        <stop offset="1" stop-color="var(--haze)"/>
      </linearGradient></defs>
      ${scenes[motif](`url(#${id})`, level)}
    </svg>`;
    return label;
  };
}
