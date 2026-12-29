import test from 'node:test';
import assert from 'node:assert/strict';
import { mountFeature } from './interaction-composition.js';
import { mountHome } from './tv-home/home.js';

function card(id, label, value) {
  return {
    dataset: { actionId: String(id) },
    value,
    getAttribute(name) { return this[name] ?? null; },
    setAttribute(name, value) { this[name] = value; },
    removeAttribute(name) { delete this[name]; },
    contains(element) { return element === this; },
    closest() { return this; },
    querySelector(selector) {
      return { textContent: selector === '.widget-label' ? label : this.value };
    },
  };
}

function fixture(cards, activeElement) {
  const listeners = new Map();
  const doc = {
    activeElement,
    head: { append(sheet) { doc.sheet = sheet; } },
    createElement: () => ({
      ownerDocument: doc, dataset: {}, textContent: '',
      append(...children) { this.children = [...this.children ?? [], ...children]; },
      replaceChildren() { this.innerHTML = ''; },
      setAttribute(name, value) { this[name] = value; },
      remove() { this.removed = true; },
    }),
  };
  return {
    ownerDocument: doc, listeners,
    matches: () => false,
    querySelectorAll: () => cards,
    before(panel) { this.panel = panel; },
    addEventListener: (type, fn) => listeners.set(type, fn),
    removeEventListener(type, fn) {
      assert.equal(listeners.get(type), fn);
      listeners.delete(type);
    },
  };
}

test('start action previews without focus; focus and data reuse live nodes and clear stale values', () => {
  const first = card(1, 'Audio', 'Audio');
  const second = card(2, 'Room', '20 °C');
  const root = fixture([first, second]);
  const reveals = [];
  const feature = mountFeature(root, { startActionId: 2, reveal: node => reveals.push(node) });
  const { panel } = root;
  const [title, detail] = panel.children;
  assert.equal(panel['aria-hidden'], 'true');
  assert.equal(panel.role, 'presentation');
  assert.equal(title.textContent, 'Room');
  assert.equal(detail.textContent, '20 °C');
  second.value = '21 °C';
  feature.refresh();
  assert.equal(detail.textContent, '21 °C');
  assert.equal(reveals.length, 0);
  root.listeners.get('focusin')({ target: first });
  assert.equal(title.textContent, 'Audio');
  assert.equal(detail.textContent, '');
  first.value = '<b>Playing</b>';
  feature.refresh();
  assert.equal(detail.textContent, first.value);
  assert.deepEqual(reveals, [title]);
  feature.dispose();
  assert.equal(root.listeners.size, 0);
  assert.ok(panel.removed && root.ownerDocument.sheet.removed);
  assert.equal(title.textContent + detail.textContent, '');
});

test('existing focus wins over start; absent start falls back to first action only', () => {
  const cards = [card(3, '', 'First'), card(4, 'Second', '')];
  const focused = fixture(cards, cards[1]);
  mountFeature(focused, { startActionId: 3 });
  assert.equal(focused.panel.children[0].textContent, 'Second');
  const root = fixture(cards);
  mountFeature(root, { startActionId: 99 });
  assert.equal(root.panel.children[0].textContent, 'First');
  assert.equal(mountFeature(fixture([])), null);
});

const png = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAADUlEQVR4nGP4z8AARAAI/gH/xp559wAAAABJRU5ErkJggg==';
const entry = {artwork: png, role: 'backdrop', accent: '#317dae', caption: '2025 · Nature'};

function controlImages(doc) {
  const create = doc.createElement;
  const pending = [];
  doc.createElement = tag => {
    const node = create(tag);
    node.style = {
      setProperty(key, value) { this[key] = value; },
      removeProperty(key) { delete this[key]; },
    };
    if (tag === 'img') {
      node.removeAttribute = key => delete node[key];
      node.remove = () => { node.removed = true; };
      node.decode = () => new Promise((resolve, reject) => pending.push({node, resolve, reject}));
    }
    return node;
  };
  return pending;
}

test('scoped featured assets reject mixed and stale sources before decoding',async()=>{
  const cards=[card(1,'One',''),card(2,'Two','')];
  const root=fixture(cards), pending=controlImages(root.ownerDocument);
  const asset='a'.repeat(64), requests=[];
  const media={1:{asset,role:'cover',caption:'Scoped'},2:{...entry,asset}};
  const feature=mountFeature(root,{media,resolvePreview:id=>new Promise(resolve=>requests.push({id,resolve}))});
  const focus=target=>root.listeners.get('focusin')({target});
  const bytes=Uint8Array.from(atob(png.split(',')[1]),s=>s.charCodeAt(0));
  focus(cards[1]);
  requests[0].resolve(bytes);await Promise.resolve();
  assert.equal(requests.length,1);
  assert.equal(pending.length,0);
  focus(cards[0]);
  requests[1].resolve(bytes);await Promise.resolve();
  pending[0].resolve();await Promise.resolve();
  assert.equal(root.panel.dataset.mediaArt,'cover');
  assert.equal(cards[0]['aria-description'],'Scoped');
  feature.dispose();
});

test('media follows only the current action, including late completion, replacement and disposal', async () => {
  const cards = [card(1, 'One', 'Live'), card(2, 'Two', ''), card(3, 'Other', '')];
  const root = fixture(cards);
  const pending = controlImages(root.ownerDocument);
  const media = {1: entry, 2: {...entry, role: 'cover'}};
  const feature = mountFeature(root, {media, motifs: {2: 'audio'}});
  const {panel} = root;
  const detail = panel.children[1];
  const focus = target => root.listeners.get('focusin')({target});
  assert.equal(detail.textContent, 'Live');
  focus(cards[1]);
  pending[0].resolve();
  await Promise.resolve();
  assert.equal(panel.dataset.mediaArt, undefined);
  pending[1].resolve();
  await Promise.resolve();
  assert.equal(panel.dataset.mediaArt, 'cover');
  assert.equal(panel.style['--media-accent'], entry.accent);
  assert.equal(detail.textContent, entry.caption);
  assert.equal(cards[1]['aria-description'], entry.caption);
  media[2] = {...entry, role: 'poster'};
  feature.refresh();
  assert.equal(pending[1].node.src, undefined);
  assert.equal(cards[1]['aria-description'], undefined);
  assert.equal(panel.dataset.mediaArt, undefined);
  assert.equal(panel.style['--media-accent'], undefined);
  assert.equal(detail.textContent, '');
  pending[2].reject();
  await Promise.resolve();
  assert.equal(panel.dataset.motif, 'audio');
  focus(cards[0]);
  feature.dispose();
  pending[3].resolve();
  await Promise.resolve();
  assert.equal(panel.dataset.mediaArt, undefined);
  assert.equal(detail.textContent, '');
});

test('rejects non-decimal keys, remote, malformed and oversized images before decode', async () => {
  const root = fixture([card(1, 'One', ''), card('01', 'Other', '')]);
  const pending = controlImages(root.ownerDocument);
  const media = {'01': entry};
  const feature = mountFeature(root, {media});
  for (const artwork of ['https://example.org/a.png', '//example.org', 'data:image/svg+xml;base64,AAAA',
    'data:image/png;base64,AAAA', png + '\n', png.slice(0,-1) + '!', png.slice(0,-4) + 'A'.repeat(349528)]) {
    media[1] = {...entry, artwork};
    feature.refresh();
  }
  media[1] = {...entry, role: 'constructor'};
  feature.refresh();
  root.listeners.get('focusin')({target: root.querySelectorAll()[1]});
  assert.equal(pending.length, 0);
  media[1] = {...entry, role: 'thumbnail', accent: 'url(https://example.org)', caption: '<img>'};
  root.listeners.get('focusin')({target: root.querySelectorAll()[0]});
  pending[0].resolve();
  await Promise.resolve();
  assert.equal(root.panel.style['--media-accent'], undefined);
  assert.equal(root.panel.children[1].textContent, '<img>');
});

function homeFixture(t, options = {}) {
  const buttons = [];
  const doc = {
    querySelector: () => null,
    createElement(tag) {
      const children = [{}, {}, {}];
      const node = {
        children, firstChild: children[0], lastChild: {append() {}}, dataset: {},
        style: {setProperty() {}}, classList: {toggle() {}},
        getAttribute(key) { return this[key]; },
        setAttribute(key, val) { this[key] = val; },
        focus() { doc.activeElement = this; this.onfocus(); },
        replaceChildren() {},
      };
      if (tag === 'button') buttons.push(node);
      return node;
    },
  };
  const pending = controlImages(doc);
  const hero = doc.createElement('div');
  const root = {
    ...doc.createElement('main'), ownerDocument: doc,
    querySelector: sel => sel === '.hero' ? hero : {append() {}},
    append() {}, removeAttribute() {}, addEventListener() {}, removeEventListener() {},
  };
  const home = mountHome(root, {
    motion: false, catalog: {read: () => ({entries: []})},
    activities: [{id: 'one', label: 'Lamp', level: 0}, {id: 'two', label: 'Other'}],
    layout: {rows: [{title: 'Room', items: ['one', 'two']}],
      motifs: {one: 'lighting', two: 'lighting'}, readings: {one: 'brightness'}, ...options},
  });
  t.after(() => home.dispose());
  return {root, home, doc, hero, buttons, pending};
}

test('Home clears the image and caption on focus without waiting for motion; respects grid and artwork off', async t => {
  const media = {one: entry, hidden: entry};
  const {root, hero, buttons, pending, home} = homeFixture(t, {media});
  pending[0].resolve();
  await Promise.resolve();
  assert.equal(root.dataset.mediaArt, 'backdrop');
  assert.equal(hero.children[2].textContent, `Brightness: 0% · ${entry.caption}`);
  home.update('one', {detail: 'On'});
  buttons[1].focus();
  assert.equal(root.dataset.mediaArt, undefined);
  assert.equal(pending[0].node.src, undefined);
  assert.doesNotMatch(hero.children[2].textContent, /Nature/);
  assert.equal(pending.length, 1);
  for (const composition of [{mode:'grid'}, {mode:'feature', artwork:false}]) {
    assert.equal(homeFixture(t, {media, meta:{ozma_ir:{composition}}}).pending.length, 0);
  }
});

test('Home uses level independently of progress, including with motion disabled', t => {
  const {root, home, doc, hero, buttons} = homeFixture(t);
  assert.equal(root.dataset.level, '0');
  home.update('one', {detail: 'On', progress: 25, level: 50});
  assert.equal(hero.children[2].textContent, 'Brightness: 50% · On');
  assert.equal(doc.activeElement, buttons[0]);
  home.update('one', {detail: 'On', progress: 25});
  assert.equal(root.dataset.level, undefined);
  assert.equal(hero.children[2].textContent, 'On');
  home.update('one', {level: 100});
  assert.equal(root.dataset.level, '100');
  buttons[1].focus();
  assert.equal(root.dataset.level, undefined);
  assert.doesNotMatch(hero.children[2].textContent, /%/);
});

test('appearance is bounded and the sheet is local to this feature', () => {
  const root = fixture([card(1, 'One', '')]);
  mountFeature(root, { appearance: {
    material: 'luminous', typography: 'technical', palette: 'red;}body{display:none}',
  } });
  const { dataset } = root.panel;
  assert.equal(dataset.material, 'luminous');
  assert.equal(dataset.typography, 'technical');
  assert.equal(dataset.palette, undefined);
  const css = root.ownerDocument.sheet.textContent;
  assert.ok(css.includes(`[data-ozma-feature="${dataset.ozmaFeature}"]`));
  assert.doesNotMatch(css, /body|display:none/);
});

test('action IDs select distinct static scenes; unknown or removed motifs clear the layer', () => {
  const names = ['cinema', 'audio', 'workspace', 'lighting', 'play', 'time'];
  const motifs = Object.fromEntries([...names, 'constructor', '<img>', ['audio']].map((name, i) => [i, name]));
  const cards = Object.keys(motifs).map(id => card(id, 'Same title', ''));
  const root = fixture(cards);
  const feature = mountFeature(root, { motifs });
  const { panel } = root;
  const art = panel.children[2];
  const scenes = new Set();
  for (const [index, target] of cards.entries()) {
    root.listeners.get('focusin')({ target });
    assert.equal(panel.dataset.motif, names[index]);
    if (index >= names.length) {
      assert.equal(art.innerHTML, '');
      continue;
    }
    assert.match(art.innerHTML, /<svg .*aria-hidden="true"/);
    assert.doesNotMatch(art.innerHTML, /<text|<animate|<script|href=/);
    scenes.add(art.innerHTML);
  }
  assert.equal(scenes.size, names.length);
  root.listeners.get('focusin')({ target: cards[0] });
  delete motifs[0];
  feature.refresh();
  assert.equal(art.innerHTML, '');
  assert.equal(panel.dataset.motif, undefined);
});

test('instrument hierarchy promotes only a visible live reading, leaving supporting controls intact', () => {
  const timer = card(42, 'Tea', '2 min');
  const stop = card(7, 'Stop', 'Stop');
  const root = fixture([timer, stop]);
  const values = new Map([[9, 0]]);
  const options = {
    appearance: {hierarchy: 'instrument'}, motifs: {42: 'time'},
    readings: {42: {field: 'timer.level', kind: 'remaining'}},
    fieldByKey: new Map([['timer.level', {id: 9, type: 'uint'}]]), values,
  };
  const feature = mountFeature(root, options);
  const [title, detail] = root.panel.children;
  assert.equal(title.className, 'ozma-feature-title');
  assert.equal(title.textContent, 'Remaining: 0%');
  assert.equal(detail.textContent, 'Tea · 2 min');
  assert.equal(timer['aria-description'], title.textContent);
  values.clear();
  feature.refresh();
  assert.equal(title.textContent, 'Tea');
  assert.equal(detail.textContent, '2 min');
  values.set(9, 50);
  feature.refresh();
  assert.equal(title.textContent, 'Remaining: 50%');
  root.listeners.get('focusin')({target: stop});
  assert.equal(title.textContent, 'Stop');
  assert.equal(detail.textContent, '');
  assert.equal(timer['aria-description'], undefined);
  assert.deepEqual(root.querySelectorAll().map(c => c.dataset.actionId), ['42', '7']);
  feature.dispose();

  for (const override of [{appearance: null}, {appearance: {hierarchy: ['instrument']}}, {motifs: undefined}]) {
    const other = fixture([timer]);
    const mounted = mountFeature(other, {...options, ...override});
    assert.equal(other.panel.children[0].textContent, 'Tea');
    assert.equal(other.panel.children[1].textContent, 'motifs' in override ? '2 min' : 'Remaining: 50% · 2 min');
    mounted.dispose();
  }
});

for (const [motif, kind] of [['time', 'remaining'], ['lighting', 'brightness'], ['workspace', 'progress']]) {
  test(`${motif} reads only the declared uint, reuses unchanged art and clears on focus`, () => {
    const first = card(7, 'Activity', '99%');
    const other = card(8, 'Other', '');
    const root = fixture([first, other]);
    const field = {id: 42, type: 'uint'};
    const values = new Map([[7, 23]]);
    const hint = {field: 'timer.level', kind};
    const feature = mountFeature(root, {
      motifs: {7: motif, 8: motif}, readings: {7: hint},
      fieldByKey: new Map([[hint.field, field]]), values,
    });
    const {panel} = root;
    const [, detail, art] = panel.children;
    const plain = art.innerHTML;
    const scenes = new Set([plain]);
    for (const level of [0, 50, 100]) {
      values.set(42, level);
      feature.refresh();
      assert.equal(panel.dataset.level, String(level));
      assert.equal(first['aria-description'].toLowerCase(), `${kind}: ${level}%`);
      assert.equal(detail.textContent, `${first['aria-description']} · 99%`);
      scenes.add(art.innerHTML);
      art.innerHTML = 'unchanged';
      feature.refresh();
      assert.equal(art.innerHTML, 'unchanged');
    }
    assert.equal(scenes.size, 4);
    for (const bad of [undefined, null, false, '50', 1.5, -1, 101, NaN, Infinity]) {
      values.set(42, bad);
      feature.refresh();
      assert.equal(panel.dataset.level, undefined);
      assert.equal(art.innerHTML, plain);
      assert.equal(first['aria-description'], undefined);
      assert.equal(detail.textContent, '99%');
    }
    values.set(42, 50);
    field.type = 'int';
    feature.refresh();
    assert.equal(panel.dataset.level, undefined);
    field.type = 'uint';
    hint.kind = kind === 'remaining' ? 'progress' : 'remaining';
    feature.refresh();
    assert.equal(panel.dataset.level, undefined);
    hint.kind = kind;
    feature.refresh();
    assert.equal(panel.dataset.level, '50');
    root.listeners.get('focusin')({target: other});
    assert.equal(panel.dataset.level, undefined);
    assert.equal(art.innerHTML, plain);
    assert.equal(first['aria-description'], undefined);
    assert.equal(detail.textContent, '');
  });
}
