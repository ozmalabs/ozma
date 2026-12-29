import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { join } from 'node:path'
import test from 'node:test'
import ts from 'typescript'

const dir = process.env.OZMA_OCELOT_WASM_DIR
test('selection over arbitrary candidates and fact keys', { skip: !dir }, async () => {
  const load = code => import(`data:text/javascript,${encodeURIComponent(code)}`)
  const runtime = await load(await readFile(join(dir, 'substrate_wasm.js'), 'utf8'))
  runtime.initSync({ module: await readFile(join(dir, 'substrate_wasm_bg.wasm')) })
  const source = await readFile(new URL('../src/intent/selection.ts', import.meta.url), 'utf8')
  const { select } = await load(ts.transpile(source, { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 }))
  const plan = {
    required: { key: 'seats', op: 'Gte', value: 4 },
    preferred: { key: 'quiet', op: 'Eq', value: 1 },
    rank: { key: 'walk', direction: 'min' },
  }
  const rooms = [{ seats: 2, quiet: 1, walk: 1 }, { seats: 6, quiet: 0, walk: 3 }, { seats: 4, quiet: 1, walk: 5 }]
  function run(expire) {
    const graph = new runtime.WasmSubstrate()
    try {
      return select(graph, plan, rooms, (room, key) => ({ value: room[key], source: 'fixture', validMs: expire === key ? 0 : 1000 }))
    } finally { graph.free() }
  }
  assert.equal(run().winner, rooms[2])
  assert.equal(run('quiet').winner, rooms[1])
  assert.equal(run('seats').reason, 'unknown')
  assert.equal(run('walk').reason, 'unknown')
})
