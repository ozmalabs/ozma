import test from 'node:test';
import assert from 'node:assert/strict';
import { mountFeature } from './interaction-composition.js';

function card(id, label, value) {
  return {
    dataset: { actionId: String(id) },
    value,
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
      dataset: {}, textContent: '',
      append(...children) { this.children = children; },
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
