import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import ts from 'typescript'

const source = await readFile(new URL('../src/intent/readGraph.ts', import.meta.url), 'utf8')
const js = ts.transpile(source, { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 })
const { readGraph, statusGraph, readRegistry, collectSnapshots } = await import(`data:text/javascript,${encodeURIComponent(js)}`)
const devices = [{ id: 'node:a', name: 'Private name' }, { id: 'node:b' }]
const contact = {key:'contact',unit:'seconds',source:'controller.contact',uses:['Lt'],maxAgeMs:60000,consent:'comparison'}
const app = {key:'app',unit:'boolean',source:'desktop.system_executable',uses:['Eq'],maxAgeMs:20000,consent:'explicit-apps'}
const cpu = {key:'cpu',unit:'percent',source:'node.poll.median',uses:['Lt','min'],maxAgeMs:20000,consent:'comparison'}
const status = { capability:'status', output:'node.status', resources:devices.map(d=>d.id), optionalApps:['blender','krita','example'],
  adapter:'status.v1', entity:'node', completion:'observation', requires:['read','node.use'],facts:[contact,app,cpu] }
const collect = { capability:'collect', resource:'request', output:'status.collection', input:'node.status', minInputs:1, maxInputs:8 }
const catalogue = { schema:'ozma.intent.read/1', effect:'read', version:'1', maxAgeMs:20000, operations:[status,collect] }
const graph = statusGraph(devices, [], catalogue)
const needs = new Map([['cpu',new Set(['Lt','min'])]])
assert.equal(statusGraph(devices,[],catalogue,needs).steps.length,3)
for (const patch of [{unit:'ratio'},{source:'self-report'},{uses:['Lt']},{maxAgeMs:30000},{consent:'none'}]) {
  const incompatible = {...status,facts:[contact,app,{...cpu,...patch}]}
  assert.throws(()=>statusGraph(devices,[],{...catalogue,operations:[incompatible,collect]},needs))
  assert.equal(statusGraph(devices,[],{...catalogue,operations:[incompatible,collect,status]},needs).steps.length,3)
}
const seats = {key:'capacity',unit:'seats',source:'inventory',uses:['Gte'],maxAgeMs:60000,consent:'comparison'}
const room = {capability:'room.read', entity:'room', output:'room.details', completion:'observation',resources:['room:1'],facts:[seats]}
const registry = readRegistry({...catalogue,operations:[room]})
assert.deepEqual(registry.cover('room.details','room','room:1',[seats],op=>op.capability==='room.read'),[room])
const demands = Array.from('abcdef',key=>({...seats,key}))
const providers = ['abcd','abe','cdf'].map(capability=>({...room,capability,facts:demands.filter(d=>capability.includes(d.key))}))
for (const order of [providers,[...providers].reverse()]) {
  const chosen = readRegistry({...catalogue,operations:order}).cover('room.details','room','room:1',demands,()=>true)
  assert.deepEqual(chosen.map(op=>op.capability).sort(),['abe','cdf'])
}
const desktop = {...status,capability:'desktop',adapter:'desktop.v1',facts:[app]}
const merge = {capability:'merge',input:'node.status',output:'node.status',minInputs:2,maxInputs:2}
const split = {...catalogue,operations:[desktop,merge,collect,{...status,facts:[contact,cpu]}]}
const joined = statusGraph(devices,['blender'],split,needs)
assert.equal(joined.steps.length,7)
assert.equal(statusGraph(devices,['blender'],{...catalogue,operations:[status,desktop,merge,collect]},needs).steps.length,3)
assert.throws(()=>statusGraph(devices,['blender'],{...split,operations:[...split.operations,desktop]},needs))
const calls = []
const fetchPart = async query => {
  calls.push(query.toString())
  const node_id = query.get('node_id')
  return query.has('apps') ? {node_id,desktop_apps:{evidence:'desktop.system_executable',found:['blender']}} : {node_id,last_seen_age_s:3}
}
const rows = await collectSnapshots(joined,fetchPart)
assert.equal(new Set(calls).size,4)
assert.equal(calls.length,4)
assert.equal(rows[1].node_id,'b')
assert.equal(rows[0].last_seen_age_s,3)
assert.deepEqual(rows[0].desktop_apps.found,['blender'])
await assert.rejects(collectSnapshots(joined,async q=>({...await fetchPart(q), node_id:'wrong'})))
await assert.rejects(collectSnapshots(joined,async q=>({...await fetchPart(q), last_seen_age_s:3})),/projection/)
await assert.rejects(collectSnapshots(joined,async q=>({...await fetchPart(q), desktop_apps:{evidence:'desktop.system_executable',found:['krita']}})))
if (process.argv.includes('--split')) process.stdout.write(JSON.stringify(joined))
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
