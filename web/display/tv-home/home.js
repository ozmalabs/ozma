// Views contain opaque IDs only. A trusted host binds those IDs to operations.
export function mountHome(root, {catalog, activities, layout, motion = true}) {
  const doc = root.ownerDocument;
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
  root.dataset.motion = motion ? 'on' : 'off';
  root.dataset.theme = layout.theme;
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
    hero.children[0].textContent = item?.category || tiles.get(id).title;
    hero.children[1].textContent = item?.label || 'Unavailable';
    hero.children[2].textContent = item?.detail || 'Choose another activity';
    hero.classList.toggle('changed', animate);
  }
  hero.onanimationend = () => hero.classList.remove('changed');
  function focus(id) {
    current = id;
    const {button, row} = tiles.get(id);
    memory.set(row, id);
    for (const t of tiles.values()) t.button.tabIndex = t.button === button ? 0 : -1;
    clearTimeout(timer);
    if (!hero.children[1].textContent) show(id);
    else timer = setTimeout(() => show(id, true), 135);
  }
  function paint(id) {
    const {button} = tiles.get(id);
    const item = describe(id);
    button.firstChild.textContent = item?.label || 'Unavailable';
    button.children[1].textContent = item?.detail || 'Unavailable';
    button.setAttribute('aria-disabled', String(typeof item?.run !== 'function'));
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
    if (busy || disposed) return;
    const item = describe(id);
    if (!item?.run) { status.textContent = 'Unavailable'; return; }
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
      button.dataset.id = id;
      button.style.setProperty('--tile', bindings.get(id)?.color || (id.startsWith('app:') ? '#403654' : '#284258'));
      button.onfocus = () => focus(id);
      button.onclick = () => activate(id);
      group.lastChild.append(button);
      tiles.set(id, {button, title, row});
    }
    root.querySelector('section').append(group);
  }
  function key(event) {
    if (event.repeat && ['Enter',' '].includes(event.key)) { event.preventDefault(); return; }
    const id = event.target.dataset.id;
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
    if (disposed) return;
    refresh();
    tiles.get(current || layout.start || rows[0][0]).button.focus();
  };
  resume();
  return {refresh, resume,
    update(id, {detail, progress}) {
      if (disposed || !bindings.has(id) || !tiles.has(id)) return;
      bindings.set(id, {...bindings.get(id), detail, progress});
      paint(id);
      if (current === id) show(id);
    },
    dispose() {
      disposed = true;
      clearInterval(interval); clearTimeout(timer);
      root.removeEventListener('keydown',key); root.replaceChildren();
    }};
}
