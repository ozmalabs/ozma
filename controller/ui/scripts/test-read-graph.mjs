import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import ts from 'typescript'

const source = await readFile(new URL('../src/intent/readGraph.ts', import.meta.url), 'utf8')
const js = ts.transpile(source, { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 })
const { readGraph, statusGraph } = await import(`data:text/javascript,${encodeURIComponent(js)}`)
const devices = [{ id: 'node:a', name: 'Private name' }, { id: 'node:b' }]
const graph = statusGraph(devices, [])
assert.equal(JSON.stringify(graph).includes('Private name'), false)
assert.deepEqual(graph.steps[2].inputs, [0, 1])
assert.equal(statusGraph(devices, ['blender']).steps[0].capability, 'status.apps:blender')
assert.equal(statusGraph(devices, ['krita','blender','krita']).steps[0].capability, 'status.apps:blender,krita')
assert.throws(() => statusGraph([devices[0],devices[0]], []))
assert.throws(() => statusGraph(devices, ['blender,krita']))
const base = { capability: 'load', version: '1', resource: 'example', output: 'data', maxAgeMs: 1000, inputs: [] }
const join = { ...base, inputs: [{ ...base, inputs: [base] }, { ...base, inputs: [base] }] }
assert.equal(readGraph(join).steps.length, 4)
assert.throws(() => readGraph({ ...base, inputs: [base, base] }))
base.inputs.push(base)
assert.throws(() => readGraph(base))
if (process.argv.includes('--emit')) process.stdout.write(JSON.stringify(graph))
