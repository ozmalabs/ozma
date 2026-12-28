import test from 'node:test';
import assert from 'node:assert/strict';
import { appearanceFromVibe, applyAppearance } from './interaction-appearance.js';

const primary = {
  material: 'matte', density: 'compact', typography: 'technical', shape: 'square', palette: 'warm',
};

test('exact ASCII keywords, fixed precedence and source field mapping', () => {
  assert.deepEqual(appearanceFromVibe({
    material: ['luminous', ' MATTE '], density: ' Compact ', typography: ['editorial', 'technical'],
    form: ['rounded', 'Square'], color: ['cool', 'WARM'],
  }), primary);
  assert.deepEqual(appearanceFromVibe({
    material: ['luminous'], density: 'comfortable', typography: ['editorial'],
    form: ['rounded'], color: ['cool'],
  }), {
    material: 'luminous', density: 'comfortable', typography: 'editorial', shape: 'rounded', palette: 'cool',
  });
  assert.deepEqual(appearanceFromVibe({ color: [null, ' cool '] }), { palette: 'cool' });
});

test('empty, malformed and unrelated vibes have no appearance', () => {
  for (const input of [undefined, null, {}, { motion: ['fluid'] }, {
    material: 'matte', density: ['compact'], typography: [false, 'technical serif'],
    color: ['warmer'], shape: ['square'], form: [['rounded']],
  }]) assert.equal(appearanceFromVibe(input), null);
});

function fixture() {
  const attrs = new Map();
  const sheets = new Set();
  const root = {
    ownerDocument: {
      head: { append: sheet => sheets.add(sheet) },
      createElement: name => {
        assert.equal(name, 'style');
        return { remove() { sheets.delete(this); } };
      },
    },
    setAttribute: (name, value) => attrs.set(name, value),
    getAttribute: name => attrs.get(name) ?? null,
    removeAttribute: name => attrs.delete(name),
  };
  return { attrs, sheets, root };
}

test('scoped CSS and attributes are reversible and reject arbitrary IR values', () => {
  const { root, attrs, sheets } = fixture();
  attrs.set('data-ozma-shape', 'original');
  const clean = applyAppearance(root, { ...primary, palette: 'warm"]{}body{display:none}', style: 'bad' });
  for (const [key, value] of Object.entries(primary)) {
    assert.equal(attrs.get(`data-ozma-${key}`), key === 'palette' ? undefined : value);
  }
  assert.equal(sheets.size, 1);
  const css = [...sheets][0].textContent;
  assert.ok(css.includes(`[data-ozma-appearance="${attrs.get('data-ozma-appearance')}"]`));
  assert.match(css, /forced-colors: none/);
  assert.match(css, /prefers-contrast: no-preference/);
  assert.doesNotMatch(css, /body|display:none|bad/);
  clean();
  clean();
  assert.equal(sheets.size, 0);
  assert.deepEqual([...attrs], [['data-ozma-shape', 'original']]);
});

test('unhinted definitions stay untouched; explicit themes retain styling control', () => {
  const { root, attrs, sheets } = fixture();
  for (const appearance of [null, {}, { density: 'COMPACT', shape: ['rounded'] }]) {
    const clean = applyAppearance(root, appearance);
    assert.equal(attrs.size, 0);
    assert.equal(sheets.size, 0);
    clean();
  }
  const clean = applyAppearance(root, primary, { explicitTheme: true });
  assert.equal(attrs.size, 5);
  assert.equal(sheets.size, 0);
  clean();
  assert.equal(attrs.size, 0);
});
