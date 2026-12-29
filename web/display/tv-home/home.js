import {createDisplayMotion} from '../interaction-motion.js';
import {activityArt, mediaArt} from '../activity-art.js';
import {adjustment, attachAdjustment, chapterTimeline} from './manipulation.js';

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

let paletteSerial = 0;

// Keep next-only switches in the modal across the last tab stop, including
// in browsers that otherwise move focus to browser chrome.
function cycleModal(event) {
  if (event.key !== 'Tab' || event.ctrlKey || event.altKey || event.metaKey) return;
  const controls = event.currentTarget.querySelectorAll('input:enabled,button:enabled');
  const first = controls[0], last = controls[controls.length-1];
  if (event.target !== (event.shiftKey ? first : last)) return;
  event.preventDefault();
  (event.shiftKey ? last : first).focus();
}

// The mounted view is already audience-filtered. Never search bindings, IDs,
// live details, or the wider catalogue, even for an empty query.
function activityPalette(root, tiles) {
  const doc = root.ownerDocument;
  const name = `ozma-find-${++paletteSerial}`;
  const dialog = doc.createElement('dialog');
  if (typeof dialog.showModal !== 'function' || !doc.defaultView?.MutationObserver) {
    return {open: () => false, dispose() {}};
  }
  dialog.id = name;
  dialog.setAttribute('aria-label','Find activity');
  dialog.innerHTML = `<label>Find activity
    <input autofocus role="combobox" aria-autocomplete="list" aria-expanded="true"
      aria-controls="${name}-list" aria-describedby="${name}-help" autocomplete="off" spellcheck="false">
    </label>
    <div role="listbox" aria-label="Activities" id="${name}-list"></div>
    <div role="status"></div>
    <div id="${name}-help">↑ ↓ Choose · Enter focuses only · Esc cancels</div>`;
  const input = dialog.querySelector('input');
  const list = dialog.querySelector('[role=listbox]');
  const message = dialog.querySelector('[role=status]');
  const style = doc.createElement('style');
  style.textContent = `
    dialog#${name}[open] {display:flex;flex-direction:column;gap:1rem;width:min(32rem,94vw);
      max-height:94dvh;padding:clamp(.9rem,3vw,1.5rem);border:1px solid #546279;border-radius:1.25rem;
      background:#141e30;color:#f5f7ff;font:1rem/1.4 system-ui;box-shadow:0 1rem 5rem #0008}
    #${name}::backdrop {background:#050913b8}
    #${name} label {font-size:1.2rem;font-weight:600;min-width:0}
    #${name} input {display:block;width:100%;margin-top:.7rem;padding:.7rem;border:0;border-radius:.55rem;
      background:#091120;color:inherit;font:1rem system-ui;outline:2px solid #90f4df;outline-offset:2px}
    #${name}-list {overflow:auto;max-height:45dvh;min-height:3rem;overscroll-behavior:contain}
    #${name} :empty:not(input) {display:none}
    #${name} button {flex:none}
    #${name} [role=option] {padding:.7rem .85rem;overflow-wrap:anywhere;cursor:pointer;border-radius:.55rem}
    #${name} [aria-selected=true] {background:#90f4df;color:#092328;font-weight:600}
    #${name} [role=option]:hover {text-decoration:underline}
    #${name}-help {color:#c0ccdc;font-size:.9rem}
    #${name}-hint {display:none}
    @media (min-width:960px) and (pointer:fine) {#${name}-hint {display:inline}}
  `;
  doc.head.append(style);
  const switches = root.dataset.access === 'switch';
  const hint = doc.createElement(switches ? 'button' : 'span');
  hint.id = `${name}-hint`;
  hint.textContent = switches ? 'Find activity' : 'Ctrl/⌘ K · Find';
  root.querySelector('footer output').before(hint);
  let matches = [], index = 0;
  const blocked = () => root.closest('[inert],[hidden],[aria-hidden=true],[data-rest],[data-manipulation]');
  // A host can put Home to rest while the modal is in the top layer.
  const observer = new MutationObserver(changes => {
    if (blocked() || !visible(root)) close();
    else if (changes.some(({target}) => target.matches('button > strong') ||
      target.querySelector('button[data-id] > strong'))) filter();
  });
  function visible(node) {
    return !node.closest('[hidden],[inert],[aria-hidden=true]') && node.getClientRects().length &&
      (node.checkVisibility?.({opacityProperty:true,visibilityProperty:true}) ??
        doc.defaultView.getComputedStyle(node).visibility === 'visible');
  }
  function close() {
    observer.disconnect();
    dialog.close(); // Native modal focus restoration, including on Escape.
    dialog.remove();
    input.value = '';
    input.removeAttribute('aria-activedescendant');
    list.replaceChildren();
    matches = [];
  }
  function select(next) {
    if (!matches.length) return;
    list.children[index]?.setAttribute('aria-selected','false');
    index = (next + matches.length) % matches.length;
    const option = list.children[index];
    option.setAttribute('aria-selected','true');
    if (switches && doc.activeElement !== input) message.textContent = option.textContent;
    input.setAttribute('aria-activedescendant',option.id);
    option.scrollIntoView({block:'nearest',behavior:'instant'});
  }
  function choose(i) {
    const button = matches[i];
    if (!button) return;
    if (blocked()) return close();
    if (!visible(button.firstChild) || button.firstChild.textContent !== list.children[i].textContent) return filter();
    close();
    button.focus();
  }
  function filter() {
    if (blocked()) return close();
    const query = input.value.trim().toLowerCase();
    matches = [];
    list.replaceChildren();
    input.removeAttribute('aria-activedescendant');
    for (const {button} of tiles.values()) {
      const label = button.firstChild;
      if (!root.contains(button) || !visible(label) || !label.textContent.toLowerCase().includes(query)) continue;
      const i = matches.push(button) - 1;
      const option = doc.createElement('div');
      option.id = `${name}-${i}`;
      option.setAttribute('role','option');
      option.setAttribute('aria-selected','false');
      option.textContent = label.textContent;
      option.onmousedown = e => e.preventDefault();
      option.onclick = () => choose(i);
      list.append(option);
    }
    message.textContent = matches.length ? '' : 'No matching activities';
    select(0);
  }
  input.oninput = filter;
  dialog.oncancel = e => { e.preventDefault(); close(); };
  function open() {
    if (blocked() || doc.querySelector('dialog[open],[aria-modal=true]:not([hidden])') || !visible(root)) return false;
    doc.body.append(dialog);
    dialog.showModal();
    observer.observe(root, {subtree:true, childList:true, attributes:true,
      attributeFilter:['inert','hidden','aria-hidden','data-rest','data-manipulation']});
    filter();
    return true;
  }
  if (switches) {
    hint.onclick = open;
    hint.setAttribute('aria-haspopup','dialog');
    for (const [label, action] of [['Next activity',()=>select(index+1)],['Focus activity',()=>choose(index)],['Cancel',close]]) {
      const control = doc.createElement('button');
      control.textContent = label;
      control.onclick = action;
      dialog.append(control);
    }
  }
  dialog.onkeydown = e => {
    if (switches) cycleModal(e);
    if (e.target !== input && e.key !== 'Escape') return;
    if (e.isComposing || !['ArrowDown','ArrowUp','Enter','Escape'].includes(e.key)) return;
    e.preventDefault();
    if (e.key === 'Escape' || blocked()) close();
    else if (e.key === 'Enter') { if (!e.repeat) choose(index); }
    else select(index + (e.key === 'ArrowDown' ? 1 : -1));
  };
  return {
    open(event) {
      if (event.defaultPrevented || event.repeat || event.isComposing || event.altKey || event.shiftKey ||
          !(event.ctrlKey || event.metaKey) || event.key.toLowerCase() !== 'k' ||
          event.target.isContentEditable || event.target.closest('input,textarea,select,[role=textbox]') ||
          !open()) return false;
      event.preventDefault();
      return true;
    },
    dispose() { close(); style.remove(); hint.remove(); },
  };
}

// Native controls keep each draft operation reachable with Next (Tab) and
// Select (Enter/Space). The same model owns pending requests across dismissals.
function switchAdjustment(root, button, {label,adjust:spec}) {
  const doc = root.ownerDocument;
  const dialog = doc.createElement('dialog');
  dialog.className = 'switch-editor';
  dialog.setAttribute('aria-label',label);
  dialog.innerHTML = `<h2></h2><output role="status" aria-atomic="true"></output>
    <div role="group" aria-label="Change preview"></div>`;
  dialog.firstChild.textContent = label;
  button.setAttribute('aria-haspopup','dialog');
  const output = dialog.querySelector('output');
  const group = dialog.querySelector('div');
  const timeline = chapterTimeline(spec);
  const format = n => timeline ? `${timeline.format(n)} · ${timeline.label(n)}` : `${n} ${spec.unit ?? ''}`.trim();
  const messages = {preview:'Preview',request:'Sending',acknowledged:'Accepted · Waiting for reading',
    uncertain:'Result unknown',rejected:'Declined',confirmed:'Confirmed',reconciled:'Updated by device'};
  let draft, original;
  const editor = adjustment(spec, state => {
    if (!dialog.open) return;
    const {phase,live} = state;
    draft = state.draft;
    original ??= live;
    output.textContent = `${messages[phase]}: ${format(draft)} · Live: ${format(live)}`;
    const locked = ['request','acknowledged','uncertain'].includes(phase);
    if (locked && (group.contains(doc.activeElement) || doc.activeElement === apply)) cancel.focus();
    for (const control of group.children) control.disabled = locked;
    apply.disabled = phase !== 'preview';
    cancel.textContent = phase === 'preview' ? 'Cancel' : 'Close';
  });
  function add(parent, text, action) {
    const control = doc.createElement('button');
    control.type = 'button';
    control.textContent = text;
    control.onclick = action;
    parent.append(control);
    return control;
  }
  for (const step of timeline ? [1,5] : [spec.step]) {
    for (const sign of [-1,1]) {
      add(group,`${sign < 0 ? 'Decrease' : 'Increase'} ${step} ${spec.unit ?? ''}`,
        () => editor.preview(timeline ? timeline.move(draft,sign*step) : draft+sign*step));
    }
  }
  if (timeline?.entries.length) {
    add(group,'Previous chapter',()=>editor.preview(timeline.adjacent(draft,-1)));
    add(group,'Next chapter',()=>editor.preview(timeline.adjacent(draft,1)));
  }
  add(group,'Minimum',()=>editor.preview(spec.min));
  add(group,'Maximum',()=>editor.preview(spec.max));
  add(group,'Original',()=>editor.preview(original));
  const cancel = add(dialog,'Cancel',close);
  const apply = add(dialog,'Apply',()=>editor.submit());
  const observer = new MutationObserver(()=>{
    if (root.closest('[inert],[hidden],[aria-hidden=true],[data-rest]')) close();
  });
  function close() {
    if (!dialog.open) return;
    observer.disconnect();
    editor.close();
    delete root.dataset.manipulation;
    dialog.close();
    dialog.remove();
  }
  dialog.oncancel = e => {e.preventDefault();close();};
  dialog.onkeydown = e => {
    cycleModal(e);
    if (e.repeat && ['Enter',' '].includes(e.key)) e.preventDefault();
  };
  return {close,observe:editor.observe,activate() {
    if (dialog.open || root.dataset.manipulation || doc.querySelector('dialog[open]')) return;
    original = undefined;
    button.focus();
    root.dataset.manipulation = 'switch';
    doc.body.append(dialog);
    dialog.showModal();
    observer.observe(root,{attributes:true,attributeFilter:['hidden','aria-hidden','inert','data-rest']});
    editor.open();
    (group.firstChild.disabled ? cancel : group.firstChild).focus();
  }};
}

// Views contain opaque IDs only. A trusted host binds those IDs to operations.
export function mountHome(root, {catalog, activities, layout, motion = true, design = 'fluid', resolvePreview}) {
  const doc = root.ownerDocument;
  const baseline = design === 'baseline';
  const access = new URLSearchParams(doc.defaultView?.location.search).getAll('access');
  const switches = access.length === 1 && access[0] === 'switch' && !!doc.defaultView?.MutationObserver &&
    typeof doc.createElement('dialog').showModal === 'function';
  if (switches) root.dataset.access = 'switch';
  else delete root.dataset.access;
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
  if (switches) root.querySelector('footer').firstChild.textContent = 'Tab · Next　 Enter or Space · Select';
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
    if (disposed) return;
    const moved = current && current !== id;
    current = id;
    const {button, row} = tiles.get(id);
    memory.set(row, id);
    for (const t of tiles.values()) t.button.tabIndex = switches || t.button === button ? 0 : -1;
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
    tiles.get(id).button.setAttribute('aria-busy','true');
    status.textContent = `Opening ${item.label}…`;
    let result;
    try { result = await item.run(); } catch { result = 'unknown'; }
    if (disposed) return;
    busy = false;
    tiles.get(id).button.removeAttribute('aria-busy');
    refresh();
    status.textContent = `${item.label} · ${result === 'acknowledged' ? 'Request accepted' :
      result === 'rejected' || result === 'denied' ? 'Declined' : result === 'unavailable' ? 'Unavailable' : 'Result unknown'}`;
  }
  for (const {title, items} of layout.rows) {
    const group = doc.createElement('div');
    group.setAttribute('role','group');
    group.setAttribute('aria-label',title);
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
      const editor = item?.adjust && (switches ? switchAdjustment : attachAdjustment)(root, button, item, status);
      button.onclick = () => activate(id);
      group.lastChild.append(button);
      tiles.set(id, {button, title, row, editor});
    }
    root.querySelector('section').append(group);
  }
  const palette = activityPalette(root, tiles);
  function key(event) {
    if (event.repeat && ['Enter',' '].includes(event.key)) { event.preventDefault(); return; }
    const id = event.target.dataset.id;
    if (disposed || root.inert) return;
    if (root.dataset.manipulation) return tiles.get(id)?.editor?.key?.(event);
    if (!busy && palette.open(event)) return;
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
      palette.dispose();
      preview?.(null, null);
      tiles.get(current)?.editor?.close();
      feedback.dispose();
      delete root.dataset.access;
      delete root.dataset.motif;
      delete root.dataset.level;
      clearInterval(interval); clearTimeout(timer);
      root.removeEventListener('keydown',key); root.replaceChildren();
    }};
}
