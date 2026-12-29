import {createDisplayMotion} from '../interaction-motion.js';
import {activityArt, mediaArt} from '../activity-art.js';
import {attachAdjustment} from './manipulation.js';

function setText(node, text) {
  if (node.textContent !== text) node.textContent = text;
}

// Single-stroke pictograms leave the label and live value as the accessible name.
const symbols = {
  film:'M5 3h14v18H5z M5 8h14M5 16h14M9 3v5m6-5v5M9 16v5m6-5v5',
  music:'M3 10v4m4-8v12m5-15v18m5-13v8m4-6v4',
  desk:'M2 4h20v13H2z M12 17v4m-5 0h10',
  discover:'M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0 M17 7l-3 7-7 3 3-7z',
  'app:moonfin':'M19 16A9 9 0 0 1 9 4a9 9 0 1 0 10 12z',
  'app:youtube':'M6 5h12q4 0 4 4v6q0 4-4 4H6q-4 0-4-4V9q0-4 4-4z M10 9l5 3-5 3z',
  'app:kodi':'M12 2l10 10-10 10L2 12zM16 6l-6 6 6 6M10 9v6',
  stock:'M2 11l10-9 10 9M5 9v12h5v-7h4v7h5V9',
  custom:'M3 6h4m4 0h10M3 17h10m4 0h4M7 3h4v6H7zM13 14h4v6h-4z',
  timer:'M20 14a8 8 0 1 1-16 0 8 8 0 0 1 16 0M9 2h6m-3 0v4m0 8 3-4m3-3 2-2',
  job:'M4 13v7h16v-7M12 15V3m-5 5 5-5 5 5',
  lights:'M9 17c0-4-4-4-4-9a7 7 0 0 1 14 0c0 5-4 5-4 9zM10 21h4',
  audio:'M3 9h4l6-5v16l-6-5H3zM16 9q3 3 0 6m3-9q6 6 0 12',
  hdmi:'M2 7h20v6l-4 4H6l-4-4zM7 11h10',
  pc:'M6 2h12v20H6zM10 6h4M15 15a3 3 0 1 1-6 0 3 3 0 1 1 6 0',
  live:'M2 7h20v13H2zM8 3l4 4 4-4M10 11l4 2.5-4 2.5z',
  guide:'M3 4h18v16H3zM3 10h18M3 15h18M9 4v16',
  weather:'M17 12a5 5 0 1 1-10 0 5 5 0 0 1 10 0M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1 1m12 12 1 1M5 19l1-1M18 6l1-1',
  calendar:'M3 5h18v16H3zM3 10h18M8 3v4m8-4v4',
  room:'M9 14V5a3 3 0 0 1 6 0v9a5 5 0 1 1-6 0M12 10v8',
};

// Views contain opaque IDs only. A trusted host binds those IDs to operations.
export function mountHome(root, {catalog, activities, layout, motion = true, design = 'fluid', resolvePreview}) {
  const doc = root.ownerDocument;
  const baseline = design === 'baseline';
  const feedback = createDisplayMotion(layout, {reducedMotion:!motion || design !== 'fluid'});
  const bindings = new Map(activities.map(item => [item.id, item]));
  let apps, foreground, current, busy = false, disposed = false, timer;
  const tiles = new Map();
  const rows = [];
  const memory = new Map();
  root.innerHTML = `<div class="sky"></div><header><strong>Ozma</strong><span></span><time></time></header>
    <div class="hero"><small></small><h1></h1><p></p></div><section></section>
    <footer>Arrows · Move　 OK · Select<output role="status"></output></footer>`;
  const hero = root.querySelector('.hero');
  const status = root.querySelector('output');
  root.querySelector('header span').textContent = layout.room;
  root.dataset.design = design;
  const gridOnly = layout.meta?.ozma_ir?.composition?.mode === 'grid';
  root.dataset.composition = gridOnly ? 'grid' : 'feature';
  const appearance = baseline ? {} : layout.meta?.ozma_ir?.appearance ?? {};
  for (const name of ['material','density','typography','shape','palette']) {
    if (appearance[name]) root.setAttribute(`data-ozma-${name}`,appearance[name]);
    else root.removeAttribute(`data-ozma-${name}`);
  }
  root.dataset.motion = motion && design !== 'still' ? 'on' : 'off';
  delete root.dataset.motif;
  delete root.dataset.level;
  let illustrate, preview, showingMedia;
  const hasMedia = id => preview && layout.media && Object.hasOwn(layout.media, id);
  if (!baseline && !gridOnly && layout.theme !== 'plain' && root.dataset.artwork !== 'off' &&
      layout.meta?.ozma_ir?.composition?.artwork !== false) {
    const scene = doc.querySelector('#landscape');
    if (scene) root.querySelector('.sky').append(scene.content.cloneNode(true));
    const art = doc.createElement('div');
    art.className = 'activity-art';
    root.append(art);
    illustrate = activityArt(root, art, layout.motifs);
    preview = mediaArt(root, () => show(current), resolvePreview);
  }
  root.dataset.theme = layout.theme==='plain' ? 'plain' :
    ({warm:'dusk',cool:'cool'}[appearance.palette] ?? layout.theme);
  const clock = () => {root.querySelector('time').textContent = new Date().toLocaleTimeString([], {hour:'2-digit',minute:'2-digit'});};
  clock();
  const interval = setInterval(clock, 30000);
  function describe(id) {
    if (id === 'stock') return {label:'TV Home', detail:'Original launcher', run:catalog.returnHome};
    if (!id.startsWith('app:')) return bindings.get(id);
    const key = id.slice(4);
    const app = apps.get(key);
    if (!app) return null;
    const available = app.present && app.available && app.installed !== false;
    return {label:app.label, detail:!available ? 'Unavailable' : key === foreground ? 'In foreground' : 'Open app',
      run:available ? () => catalog.launch(key) : null};
  }
  function show(id, animate = false) {
    const item = describe(id);
    const kind = layout.readings && Object.hasOwn(layout.readings, id) ? layout.readings[id] : undefined;
    const reading = illustrate?.(id, kind, item?.level);
    showingMedia = hasMedia(id);
    const caption = preview?.(layout.media, item && root.dataset.artwork !== 'off' ? id : null);
    setText(hero.children[0], item?.category || tiles.get(id).title);
    setText(hero.children[1], item?.label || 'Unavailable');
    const detail = reading ? item?.readingContext ?? item?.detail : item?.detail;
    setText(hero.children[2], [reading, detail, caption].filter(Boolean).join(' · ') || 'Choose another activity');
    hero.classList.toggle('changed', baseline && animate);
    if (animate && !gridOnly && !root.inert && !doc.querySelector('dialog[open]')) feedback.respond(hero, 'reveal');
  }
  hero.onanimationend = () => hero.classList.remove('changed');
  function focus(id) {
    const moved = current && current !== id;
    current = id;
    const {button, row} = tiles.get(id);
    memory.set(row, id);
    for (const t of tiles.values()) t.button.tabIndex = t.button === button ? 0 : -1;
    clearTimeout(timer);
    if (moved && !root.inert) feedback.respond(button, 'focus');
    if (moved && (root.dataset.level !== undefined || showingMedia || hasMedia(id))) show(id, true);
    else if (!hero.children[1].textContent || (!baseline && !moved)) show(id);
    else timer = setTimeout(() => show(id, true), 135);
  }
  function paint(id) {
    const {button} = tiles.get(id);
    const item = describe(id);
    setText(button.firstChild, item?.label || 'Unavailable');
    setText(button.children[1], item?.detail || 'Unavailable');
    const disabled = String(!tiles.get(id).editor && typeof item?.run !== 'function');
    if (button.getAttribute('aria-disabled') !== disabled) button.setAttribute('aria-disabled', disabled);
    const progress = item?.progress;
    button.lastChild.hidden = !Number.isFinite(progress);
    if (Number.isFinite(progress)) button.style.setProperty('--progress', `${Math.min(100,Math.max(0,progress))}%`);
  }
  function refresh() {
    if (disposed) return;
    const result = catalog.read();
    apps = new Map(result.entries.map(app => [app.key, app]));
    foreground = result.foreground;
    for (const id of tiles.keys()) paint(id);
    if (current) show(current);
  }
  async function activate(id) {
    if (busy || disposed || root.inert) return;
    if (!baseline) { clearTimeout(timer); show(id); }
    const item = describe(id);
    const {editor} = tiles.get(id);
    if (editor) return editor.activate();
    if (!item?.run) { status.textContent = 'Unavailable'; return; }
    feedback.respond(tiles.get(id).button, 'press');
    busy = true;
    status.textContent = `Opening ${item.label}…`;
    let result;
    try { result = await item.run(); } catch { result = 'unknown'; }
    if (disposed) return;
    busy = false;
    refresh();
    status.textContent = `${item.label} · ${result === 'acknowledged' ? 'Request accepted' :
      result === 'rejected' || result === 'denied' ? 'Declined' : result === 'unavailable' ? 'Unavailable' : 'Result unknown'}`;
  }
  for (const {title, items} of layout.rows) {
    const group = doc.createElement('div');
    group.innerHTML = '<h2></h2><div class="row"></div>';
    group.firstChild.textContent = title;
    const row = rows.length;
    rows.push(items);
    for (const id of items) {
      if (tiles.has(id)) throw Error('Duplicate tile');
      const button = doc.createElement('button');
      button.innerHTML = '<strong></strong><span></span><i hidden></i>';
      if (!baseline && Object.hasOwn(symbols,id)) {
        button.children[1].insertAdjacentHTML('afterend', `<svg aria-hidden="true" viewBox="0 0 24 24"><path d="${symbols[id]}"/></svg>`);
      }
      button.dataset.id = id;
      button.style.setProperty('--tile', bindings.get(id)?.color || (id.startsWith('app:') ? '#403654' : '#284258'));
      button.onfocus = () => focus(id);
      const item = bindings.get(id);
      const editor = item?.adjust && attachAdjustment(root, button, item, status);
      button.onclick = () => activate(id);
      group.lastChild.append(button);
      tiles.set(id, {button, title, row, editor});
    }
    root.querySelector('section').append(group);
  }
  function key(event) {
    if (event.repeat && ['Enter',' '].includes(event.key)) { event.preventDefault(); return; }
    const id = event.target.dataset.id;
    if (disposed || root.inert) return;
    if (root.dataset.manipulation) return tiles.get(id)?.editor?.key(event);
    if (event.key === 'Enter' && tiles.get(id)?.editor) {
      event.preventDefault();
      return activate(id);
    }
    if (!tiles.has(id) || !['ArrowLeft','ArrowRight','ArrowUp','ArrowDown'].includes(event.key)) return;
    event.preventDefault();
    const {row,button} = tiles.get(id);
    const box = button.getBoundingClientRect();
    const center = rect => rect.left + rect.width / 2;
    const vertical = event.key === 'ArrowUp' || event.key === 'ArrowDown';
    const sign = ['ArrowLeft','ArrowUp'].includes(event.key) ? -1 : 1;
    const choices = [...tiles.entries()].map(([key,t]) => ({key,row:t.row,rect:t.button.getBoundingClientRect()}))
      .filter(({rect}) => vertical ? (rect.top-box.top)*sign > box.height/2 :
        Math.abs(rect.top-box.top) < box.height/2 && (center(rect)-center(box))*sign > 0);
    const score = ({rect}) => (vertical ? Math.round(Math.abs(rect.top-box.top)/box.height)*100000 : 0)
      + Math.round(Math.abs(center(rect)-center(box)));
    choices.sort((a,b) => score(a)-score(b));
    const next = choices[0];
    if (!next) return;
    const remembered = vertical && next.row !== row && memory.get(next.row);
    const target = choices.find(c => c.key === remembered && Math.abs(c.rect.top-next.rect.top)<box.height/2);
    tiles.get(target?.key || next.key).button.focus();
  }
  root.addEventListener('keydown',key);
  const resume = () => {
    if (disposed || root.inert) return;
    refresh();
    tiles.get(current || layout.start || rows[0][0]).button.focus();
  };
  resume();
  return {refresh, resume,
    update(id, patch) {
      if (disposed || !bindings.has(id) || !tiles.has(id)) return;
      const previous = bindings.get(id);
      const {detail, progress} = {...previous, ...patch};
      // A fresh status without a reading clears stale artwork. A control-only
      // observation (e.g. timer duration) leaves the independent reading alone.
      const level = 'detail' in patch || 'progress' in patch || 'level' in patch ? patch.level : previous.level;
      tiles.get(id).editor?.observe(patch.adjustValue);
      const tileChanged = detail !== previous.detail || progress !== previous.progress;
      if (!tileChanged && level === previous.level) return;
      bindings.set(id, {...previous, detail, progress, level});
      if (tileChanged) paint(id);
      if (current === id) show(id);
    },
    dispose() {
      disposed = true;
      preview?.(null, null);
      tiles.get(current)?.editor?.close();
      feedback.dispose();
      delete root.dataset.motif;
      delete root.dataset.level;
      clearInterval(interval); clearTimeout(timer);
      root.removeEventListener('keydown',key); root.replaceChildren();
    }};
}
