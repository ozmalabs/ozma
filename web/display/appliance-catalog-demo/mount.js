import {sensorView} from '../appliance-catalog.js';

// Pass a createVidaaCatalog() instance. The owner supplies a fresh binding
// per admitted screen; revoke before changing audiences or subscriptions.
export function mountCatalog(root, catalog) {
  root.innerHTML = `<section aria-label="Applications">
    <h2>TV applications</h2><div class="actions"><button>Stock Home</button></div>
    <p role="status"></p><p role="status"></p></section>
    <div class="screens"><section><h2>TV · sensor</h2><output aria-label="TV reading"></output></section>
    <section><h2>Touch panel · sensor</h2><output aria-label="Touch reading"></output></section></div>`;
  const actions = root.querySelector('.actions');
  const home = actions.querySelector('button');
  const [receipt, current] = root.querySelectorAll('p');
  const [tv, touch] = root.querySelectorAll('output');
  const screens = new Map([['tv', tv], ['touch', touch]]);
  const bindings = new Map();
  const tiles = new Map();
  let generation = 0;
  let busy = false;
  let disposed = false;
  receipt.textContent = 'Last request: none';

  async function send(label, operation) {
    const id = ++generation;
    busy = true;
    receipt.textContent = `${label}: pending`;
    try {
      const result = await operation();
      if (generation === id) receipt.textContent = `${label}: ${result}`;
    } catch {
      if (generation === id) receipt.textContent = `${label}: unknown`;
    } finally {
      if (generation === id) { busy = false; refresh(); }
    }
  }
  home.onclick = () => send('Stock Home', catalog.returnHome);
  const describe = value => value == null ? 'unknown' : value ? 'yes' : 'no';
  function refresh() {
    if (disposed) return;
    const {entries, foreground} = catalog.read();
    for (const {key, label, present, installed, available} of entries) {
      if (!tiles.has(key)) {
        const button = root.ownerDocument.createElement('button');
        button.className = 'tile';
        button.innerHTML = '<span class="icon" aria-hidden="true"></span><span></span><small></small>';
        button.children[1].textContent = label;
        button.onclick = () => { if (!busy) send(label, () => catalog.launch(key)); };
        actions.insertBefore(button, home);
        tiles.set(key, button);
      }
      const button = tiles.get(key);
      catalog.renderIcon(key, button.firstChild);
      button.lastChild.textContent = `Listed: ${describe(present)} · Installed: ${describe(installed)} · Available: ${describe(available)}`;
      button.disabled = !present || !available || installed === false;
    }
    const observed = entries.find(entry => entry.key === foreground);
    current.textContent = `Foreground: ${observed?.label ?? 'no allowlisted app observed'}`;
  }
  refresh();
  function revoke(scope) {
    for (const [key, binding] of bindings) {
      if (scope === undefined || scope === key) {
        binding.dispose();
        bindings.delete(key);
      }
    }
  }
  return {
    refresh, revoke,
    bind(scope) {
      if (disposed || !screens.has(scope)) throw new Error('Inactive or unknown display');
      revoke(scope);
      const binding = sensorView(screens.get(scope));
      bindings.set(scope, binding);
      return binding.update;
    },
    dispose() {
      disposed = true;
      generation++;
      revoke();
      root.replaceChildren();
    },
  };
}

// Keep physical Home and Back with the host. Enter/OK uses native button activation.
export function enableDpad(root) {
  function move(event) {
    if (event.repeat && event.key === 'Enter') { event.preventDefault(); return; }
    const delta = {ArrowUp: -1, ArrowLeft: -1, ArrowDown: 1, ArrowRight: 1}[event.key];
    if (!delta) return;
    const buttons = [...root.querySelectorAll('button:enabled')];
    if (!buttons.length) return;
    event.preventDefault();
    const index = buttons.indexOf(event.target);
    buttons[(index + delta + buttons.length) % buttons.length].focus();
  }
  root.addEventListener('keydown', move);
  root.querySelector('button:enabled')?.focus();
  return () => root.removeEventListener('keydown', move);
}
