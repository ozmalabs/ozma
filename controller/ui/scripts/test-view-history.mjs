import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import ts from 'typescript'

const source = await readFile(new URL('../src/intent/viewHistory.ts', import.meta.url), 'utf8')
const js = ts.transpile(source, { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 })
const { emptyHistory, pictureEvent, viewingContext } = await import(`data:text/javascript,${encodeURIComponent(js)}`)
const atlas = { session: '1', sourceId: 'node:atlas' }
const vega = { session: '2', sourceId: 'node:vega' }
let state = pictureEvent(emptyHistory, atlas, false)
assert.deepEqual(state, emptyHistory)
state = pictureEvent(state, atlas, true)
assert.equal(viewingContext(state, '1', false).pictureId, atlas.sourceId)
state = pictureEvent(state, vega, true)
assert.deepEqual(viewingContext(state, '2', true), {})
assert.deepEqual(viewingContext(state, '2', false), {})
state = pictureEvent(state, atlas, false)
assert.deepEqual(viewingContext(state, '2', false), { pictureId: vega.sourceId, previousId: atlas.sourceId })
state = pictureEvent(state, vega, false)
assert.deepEqual(viewingContext(state, undefined, false), { pictureId: undefined, previousId: vega.sourceId })
state = pictureEvent(state, { ...vega, session: '3' }, true)
assert.deepEqual(state.recent, [vega.sourceId, atlas.sourceId])
console.log('Picture history checks passed')
