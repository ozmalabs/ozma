import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import ts from 'typescript'

const source = await readFile(new URL('../src/intent/readGraph.ts', import.meta.url), 'utf8')
const js = ts.transpile(source, { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 })
const { readGraph, statusGraph } = await import(`data:text/javascript,${encodeURIComponent(js)}`)
const devices = [{ id: 'node:a', name: 'Private name' }, { id: 'node:b' }]
const status = { capability:'status', output:'node.status', resources:devices.map(d=>d.id), optionalApps:['blender','krita','example'] }
const collect = { capability:'collect', resource:'request', output:'status.collection', input:'node.status', minInputs:1, maxInputs:8 }
const catalogue = { schema:'ozma.intent.read/1', effect:'read', version:'1', maxAgeMs:20000, operations:[status,collect] }
const graph = statusGraph(devices, [], catalogue)
assert.equal(JSON.stringify(graph).includes('Private name'), false)
assert.deepEqual(graph.steps[2].inputs, [0, 1])
assert.equal(statusGraph(devices, ['example'], catalogue).steps[0].capability, 'status.apps:example')
assert.equal(statusGraph(devices, ['krita','blender','krita'], catalogue).steps[0].capability, 'status.apps:blender,krita')
assert.throws(() => statusGraph([devices[0],devices[0]], [], catalogue))
assert.throws(() => statusGraph(devices, ['blender,krita'], catalogue))
assert.throws(() => statusGraph(devices, ['unknown'], catalogue))
for (const patch of [{version:'2'}, {effect:'write'}, {maxAgeMs:0}, {operations:[status,collect,status]},
  {operations:[status,{...collect,maxInputs:1}]}, {operations:[{...status,resources:['node:a']},collect]}]) {
  assert.throws(() => statusGraph(devices,[],{...catalogue,...patch}))
}
assert.ok(statusGraph(devices,[],{...catalogue,maxAgeMs:500}).steps.every(step=>step.maxAgeMs===500))
const base = { capability: 'load', version: '1', resource: 'example', output: 'data', maxAgeMs: 1000, inputs: [] }
const join = { ...base, inputs: [{ ...base, inputs: [base] }, { ...base, inputs: [base] }] }
assert.equal(readGraph(join).steps.length, 4)
assert.throws(() => readGraph({ ...base, inputs: [base, base] }))
base.inputs.push(base)
assert.throws(() => readGraph(base))
if (process.argv.includes('--emit')) process.stdout.write(JSON.stringify(graph))
