import test from 'node:test'
import assert from 'node:assert/strict'
import { episodeLabels } from '../src/media/episodeLabels'

function row(n: number, metadata: Record<string, unknown> = {}) {
  return {
    title: 'Pilot', media_type: 'episode', release_year: 2026,
    provider_item_id: `item-${n}`, metadata,
    media_identity: { work_id: 'work-private', edition_id: `edition-${n}` },
  }
}

test('appending page two distinguishes two editions and an unrelated same-title series', () => {
  const facts = { SeriesName: 'Field Notes', ParentIndexNumber: 1, IndexNumber: 50, SeriesId: 'north' }
  const first = Array.from({ length: 50 }, (_, i) => row(i, { ...facts, IndexNumber: i + 1 }))
  const second = [row(50, facts), { ...row(51, { ...facts, SeriesId: 'south' }), media_identity: null }]
  const prefix = 'Field Notes · Season 1 · Episode 50'
  assert.equal(episodeLabels(first).at(-1), prefix)
  const loaded = [...first, ...second]
  const before = structuredClone(loaded)
  assert.deepEqual(episodeLabels(loaded).slice(49), [1, 2, 3].map(n => `${prefix} · Option ${n}`))
  assert.deepEqual(loaded, before)
  assert.deepEqual(episodeLabels(second), [1, 2].map(n => `${prefix} · Option ${n}`))
})

test('use only known typed coordinates including zero, never infer from title or raw facts', () => {
  const missing = { ...row(1), metadata: undefined, raw_reference: { SeriesName: '/private/file' } }
  assert.deepEqual(episodeLabels([missing]), [''])
  assert.deepEqual(episodeLabels([missing, row(2)]), ['Option 1', 'Option 2'])
  assert.deepEqual(episodeLabels([row(1, { ParentIndexNumber: 0, IndexNumber: 0 }),
    row(2, { IndexNumber: 300 }), row(3, { ParentIndexNumber: 12 }),
    { ...row(4, { SeriesName: 'Wrong' }), media_type: 'movie' }]),
  ['Season 0 · Episode 0', 'Episode 300', 'Season 12', ''])
  for (const bad of [null, false, '1', -1, 2.5, NaN, Infinity, 2 ** 53, {}, []]) {
    assert.deepEqual(episodeLabels([row(1, { SeriesName: typeof bad === 'string' ? null : bad,
      ParentIndexNumber: bad, IndexNumber: bad })]), [''])
  }
})

test('reject paths, raw identifiers, control characters and bidi overrides in series names', () => {
  for (const SeriesName of ['/private/movie', 'C:\\hidden', '../file', 'file:secret', 'https://private',
    'a%2Fb', 'item-1', 'series-private', 'work-private', 'edition-1', '000000000000000000000000000000aa',
    'a\u202eb', 'a\u0000b', '   ', '\u200b', '／private／video']) {
    assert.deepEqual(episodeLabels([row(1, { SeriesName, SeriesId: 'series-private', Path: '/secret' })]), [''])
  }
  assert.deepEqual(episodeLabels([{ ...row(1, { SeriesName: '900050' }), provider_ids: { Tvdb: '900050' } }]), [''])
})

test('canonical equivalents, RTL and joined emoji remain readable and distinguishable', () => {
  const name = 'Café 星 🌌 👩🏽‍🚀 مرحبا'
  assert.deepEqual(episodeLabels([row(1, { SeriesName: name.normalize('NFD').replace(' ', '  ') }), row(2, { SeriesName: name })]),
    [`${name} · Option 1`, `${name} · Option 2`])
})
