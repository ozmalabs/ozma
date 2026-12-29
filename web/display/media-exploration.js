// The host binds read() to a single admitted subject. No action or playback path.
export function mountExploration(root, read) {
  const doc = root.ownerDocument;
  const button = (label, run) => {
    const b = doc.createElement('button');
    b.type = 'button'; b.textContent = label; b.onclick = run;
    return b;
  };
  const dialog = doc.createElement('dialog');
  if (typeof dialog.showModal !== 'function') return;
  dialog.className = 'media-exploration';
  dialog.setAttribute('aria-label','Explore connections');
  const panel = doc.createElement('section');
  panel.setAttribute('aria-live','polite');
  let generation = 0;
  function close() {
    ++generation;
    panel.replaceChildren();
    dialog.close();
    dialog.remove();
  }
  const exit = button('Close', close);
  dialog.oncancel = e => { e.preventDefault(); close(); };
  dialog.append(exit, panel);
  const link = value => typeof value === 'string' && /^[0-9a-f]{32}$/.test(value);
  const kinds = new Map([['series','Series'],['related','Related'],['source','Source'],
    ['edition','Edition'],['audio','Audio']]);
  async function show(choice) {
    const turn = ++generation;
    panel.textContent = 'Checking availability…';
    exit.focus();
    let view;
    try { view = await read(choice); } catch { /* fail closed */ }
    if (generation !== turn || !dialog.open) return;
    if (!view || typeof view.title !== 'string' || !Array.isArray(view.items) || view.items.length > 8) {
      panel.textContent = 'Connections unavailable';
      return;
    }
    const title = doc.createElement('h2');
    title.tabIndex = -1; title.textContent = view.title;
    panel.replaceChildren(title);
    if (view.description) {
      const detail = doc.createElement('p');
      detail.textContent = view.description; panel.append(detail);
    }
    const add = (text, token) => {
      if (link(token)) panel.append(button(text, () => show(token)));
    };
    add('Back',view.back);
    for (const item of view.items) {
      if (kinds.has(item?.kind) && typeof item.title === 'string') {
        add(`${kinds.get(item.kind)} · ${item.title}`, item.choice);
      }
    }
    add('More connections',view.more);
    add('First page',view.first);
    title.focus();
  }
  const trigger = button('Explore connections', () => {
    doc.body.append(dialog); dialog.showModal(); show();
  });
  trigger.setAttribute('aria-haspopup','dialog');
  root.append(trigger);
  return {dispose() { close(); trigger.remove(); }};
}
