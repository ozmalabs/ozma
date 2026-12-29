import {createDisplayMotion} from '../interaction-motion.js';

const opaque = value => typeof value === 'string' && /^[0-9a-f]{32}$/.test(value);
const exact = (value, keys) => value && typeof value === 'object' && !Array.isArray(value)
  && Object.keys(value).length === keys.length && keys.every(k => Object.hasOwn(value, k));

// The host supplies current trusted grants, never derived from storage or the URL.
export function mountWorkspace(root, {session, definition, owners, storage, invoke, leave}) {
  const find = selector => root.querySelector(selector);
  const motion = createDisplayMotion(definition());
  const listeners = new AbortController();
  const on = (node, event, fn) => node.addEventListener(event, fn, {signal:listeners.signal});
  const say = message => { find('[role=status]').textContent = message; };
  const home = find('#exit');
  const granted = () => {
    const s = session();
    return s?.authenticated === true && s.private === true && s.audience === 'solo'
      && opaque(s.scope) ? s.scope : null;
  };
  const scope = granted();
  let disposed = false;
  const key = `ozma.workspace.v1.${scope}`;
  const panels = [...root.querySelectorAll('[data-panel]')];
  const names = panels.map(p => p.dataset.panel);
  const tools = panels.filter(p => p.matches('[data-tool]'));
  const dock = find('#dock'), bench = find('#bench');
  const activity = name => {
    const ir = definition()?.meta?.ozma_ir;
    return (ir?.composition ?? ir)?.activities?.[`${name}.label`];
  };
  const live = names.map(name => activity(name)?.id);
  const current = () => !disposed && scope && granted() === scope;
  const controls = find('#layouts');
  controls.hidden = !scope;

  function refresh() {
    if (!current()) {
      dispose();
      return;
    }
    for (const [index, panel] of panels.entries()) {
      const a = activity(names[index]);
      panel.hidden = !opaque(live[index]) || a?.id !== live[index] || !['control','view'].includes(a.mode);
      for (const button of panel.querySelectorAll('[data-command]')) {
        button.disabled = panel.hidden || a.mode !== 'control';
      }
    }
    for (const zone of [dock, bench]) {
      const visible = tools.filter(t => t.parentNode === zone && !t.hidden);
      zone.parentNode.hidden = !visible.length;
      for (const tool of visible) {
        tool.querySelector('[data-move]').textContent = zone === dock ? 'Detach' : 'Dock';
        tool.querySelector('[data-order]').disabled = visible.length < 2;
      }
    }
  }

  function approved(record) {
    if (!current() || !exact(record, ['scope','panels','docked']) || record.scope !== scope
        || !Array.isArray(record.panels) || record.panels.length !== panels.length
        || !Number.isInteger(record.docked) || record.docked < 0 || record.docked > tools.length
        || new Set(live).size !== panels.length) return false;
    const remaining = new Set(names);
    return record.panels.every((row, index) => {
      if (!exact(row, ['name','id','mode','view']) || !remaining.delete(row.name)) return false;
      const i = names.indexOf(row.name), a = activity(row.name);
      return tools.includes(panels[i]) === (index >= panels.length - tools.length)
        && opaque(row.id) && row.id === live[i] && a?.id === row.id
        && ['view','control'].includes(row.mode) && a.mode === row.mode
        && typeof row.view === 'string' && owners[row.name].approve(row.view) === true;
    });
  }

  function snapshot() {
    const ordered = [...panels.filter(p => !tools.includes(p)), ...dock.children, ...bench.children];
    return {scope, docked:dock.children.length, panels:ordered.map(panel => {
      const name = panel.dataset.panel;
      const {id, mode} = activity(name) ?? {};
      return {name, id, mode, view:owners[name].read()};
    })};
  }

  function apply(record) {
    const split = panels.length - tools.length + record.docked;
    record.panels.forEach(({name, view}, index) => {
      const panel = panels[names.indexOf(name)];
      if (tools.includes(panel)) (index < split ? dock : bench).append(panel);
      owners[name].show(view);
    });
    refresh();
  }

  on(controls, 'click', event => {
    const op = event.target.dataset.layout;
    if (!op || !current()) return;
    try {
      const store = storage();
      if (op === 'forget') {
        store.removeItem(key);
        return say('Saved layout forgotten. Open views are unchanged.');
      }
      const saving = op === 'save';
      const record = saving ? snapshot() : JSON.parse(store.getItem(key));
      if (!approved(record)) return say('Layout unavailable. Check the saved layout and current owner permissions.');
      if (saving) {
        store.setItem(key, JSON.stringify(record));
        say('Layout saved in this browser. Documents and actions stay out of storage.');
      } else {
        apply(record);
        say('Layout restored. Documents and undo history are unchanged.');
      }
    } catch {
      say('Could not access this layout. Check storage and owner settings.');
    }
  });

  on(root, 'click', event => {
    const button = event.target.closest('button');
    const panel = button?.closest('[data-panel]');
    if (!panel) return;
    refresh();
    if (!panel.isConnected || panel.hidden || button.disabled) return;
    const name = panel.dataset.panel;
    if (button.hasAttribute('data-command')) {
      // Resolve actions only from the current definition, never presentation IDs.
      const action = definition().actions?.find(a => a.name === button.dataset.command);
      if (activity(name)?.mode === 'control' && action && owners[name].commands?.includes(action.name)) {
        say(invoke(action.id));
      }
      return;
    }
    if (button.hasAttribute('data-move')) {
      (panel.parentNode === dock ? bench : dock).append(panel);
    } else if (button.hasAttribute('data-order')) {
      const next = panel.nextElementSibling;
      if (next) next.after(panel);
      else panel.parentNode.prepend(panel);
    } else return;
    refresh();
    button.focus();
    motion.respond(panel, 'reveal');
    const position = [...panel.parentNode.children].filter(p => !p.hidden).indexOf(panel) + 1;
    say(`${panel.querySelector('h3').textContent} · ${panel.parentNode === dock ? 'Dock' : 'Detached'} · position ${position}`);
  });
  on(root, 'keydown', event => {
    if (event.key !== 'Escape' || event.defaultPrevented || event.isComposing || event.repeat
        || event.target.closest('select, dialog, [contenteditable]')) return;
    if (event.target === home) leave();
    else home.focus();
  });
  on(home, 'click', leave);
  function dispose() {
    disposed = true;
    listeners.abort();
    motion.dispose();
    root.hidden = true;
    root.replaceChildren();
  }
  refresh();
  return {refresh, dispose};
}
