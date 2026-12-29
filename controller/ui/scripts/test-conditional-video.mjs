import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import ts from 'typescript'

const source = await readFile(new URL('../src/intent/conditionalVideo.ts', import.meta.url), 'utf8')
const selectionSource = await readFile(new URL('../src/intent/selection.ts', import.meta.url), 'utf8')
const js = ts.transpile(selectionSource + '\n' + source.replace(/^import .* from '.\/selection'$/m, ''), { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 })
const { videoCondition, validateActivity } = await import(`data:text/javascript,${encodeURIComponent(js)}`)
const node = name => ({ id: `node:${name}`, name, type: 'node', ports: [{ direction: 'source', media_type: 'video' }] })
const devices = [node('Atlas'), node('Vega'), { id: 'display', name: 'Desk', ports: [{ direction: 'sink', media_type: 'video' }] }]
const context = { originId: 'display', pictureId: 'node:Atlas', hints: [{ deviceId: 'node:Atlas', name: 'Atlas', alias: 'workstation' }] }
const text = 'If my workstation is overloaded and Vega is available, suggest moving my session there.'
const resolved = videoCondition(text, devices, context)
assert.equal(resolved.current, devices[0])
assert.equal(resolved.candidate, devices[1])
assert.equal(resolved.display, devices[2])
assert.match(videoCondition(text, devices, { ...context, pictureId: 'node:Vega' }), /live picture/)
assert.match(videoCondition(text, devices, { ...context, originId: '' }), /display/)
assert.match(videoCondition(text, [...devices, node('workstation')], context), /unambiguous/)
assert.match(videoCondition(text.replace('Vega', 'Atlas'), devices, context), /distinct/)
assert.equal(videoCondition(text.replace('moving my session there', 'controlling Vega'), devices, context), null)
const compare = videoCondition('Between my workstation and Vega, show whichever has lower CPU usage here', devices, context)
assert.deepEqual(compare.rule, { kind: 'lower', metric: 'cpu_usage' })
assert.equal(compare.current, devices[0])
assert.equal(compare.candidate, devices[1])
assert.deepEqual(videoCondition('Show Vega or Atlas here, whichever has the lowest GPU load', devices, context).rule, { kind: 'lower', metric: 'gpu_usage' })
assert.deepEqual(videoCondition('Show Vega here only if its memory usage is below 70.5%', devices, context).rule, { kind: 'below', metric: 'ram_usage', limit: 70.5 })
assert.match(videoCondition('Show Vega here if CPU usage is below 101%', devices, context), /percentage/)
assert.equal(videoCondition('Show Vega here if CPU usage is below 70% and control Atlas', devices, context), null)
const query = 'Find an available computer in the office with at least 16 GB of free memory, less than 50% CPU utilisation and the lowest network latency.'
const office = { hints: [{ ...context.hints[0], room: 'Office' }] }
const selection = videoCondition(query, devices, office)
assert.deepEqual(selection.nodes, [devices[0]])
assert.equal(selection.rank, 'latency')
assert.deepEqual(selection.filter, { op: 'And', items: [{field:'bytes',limit:16e9},{field:'cpu',limit:500}] })
const grouped = 'Find a computer in Office with (under 50% CPU usage or below 40% GPU load) and under 10 ms latency ranked by most free memory'
const parsed = videoCondition(grouped, devices, office)
assert.equal(parsed.rank, 'bytes')
assert.equal(parsed.filter.op, 'And')
assert.equal(parsed.filter.items[0].op, 'Or')
assert.equal(parsed.filter.items[1].limit, 1000)
assert.match(videoCondition(grouped.replace(/[()]/g, ''), devices, office), /parentheses/)
assert.match(videoCondition(grouped.replace(')', ''), devices, office), /filters/)
assert.equal(videoCondition('Find a computer in Office with lowest GPU usage', devices, office).rank, 'gpu')
assert.equal(selection.display, undefined)
assert.match(videoCondition(query.replace('50%', '110%'), devices, office), /filter/)
assert.match(videoCondition(query.replace('office', 'attic'), devices, office), /No computers/)
assert.match(videoCondition(query.replace('free memory', 'free disk'), devices, office), /filter/)
assert.match(videoCondition(query.replace('Find', 'Show'), devices, office), /display/)
const goal = 'Find me a computer in Office for video editing with at least 16 GB of free memory, prefer under 40% GPU usage'
const edit = videoCondition(goal, devices, office)
assert.equal(edit.rank, 'bytes')
assert.deepEqual(edit.filter, {field:'bytes',limit:16e9})
assert.deepEqual(edit.prefer, {field:'gpu',limit:400})
assert.equal(videoCondition(goal + ', but prioritise responsiveness if any eligible computer exceeds 20 ms', devices, office).latencyOverride, 2000)
assert.deepEqual(videoCondition(goal.replace('under 40% GPU usage', 'a dedicated GPU'), devices, office).prefer, { capability:'gpu' })
const appGoal = videoCondition('Find a computer in Office for video editing with Blender installed and a dedicated GPU',devices,office)
assert.deepEqual(appGoal.filter,{op:'And',items:[{capability:'app',name:'blender'},{capability:'gpu'}]})
assert.match(videoCondition('Find a computer in Office for video editing with no Blender installed',devices,office), /filter/)
const novel = videoCondition(goal.replace('video editing', 'cartography'), devices, office)
assert.equal(novel.rank, undefined)
assert.deepEqual(novel.filter,edit.filter)
assert.deepEqual(novel.prefer,edit.prefer)
assert.match(videoCondition('Find a computer in Office for cartography',devices,office), /criteria/)
assert.equal(videoCondition('Find a computer in Office for cartography with Blender installed ranked by lowest latency',devices,office).rank,'latency')
for (const [activity,rank] of [['gaming','latency'],['software development','bytes'],['compiling','cpu'],['3D rendering','gpu']]) {
  assert.equal(videoCondition(`Find a computer in Office for ${activity}`,devices,office).rank, rank)
}
const activity = validateActivity({name:' Animation ',rank:'latency',required:'under 60% CPU usage',preferred:'under 10 ms latency'})
assert.equal(activity.name, 'animation')
for (const patch of [{name:'gaming'}, {name:'bad with name'}, {rank:'constructor'}, {required:'restart Atlas'}, {preferred:'under 121% GPU load'}]) {
  assert.equal(typeof validateActivity({...activity, ...patch}), 'string')
}
const custom = videoCondition('Find a computer in Office for animation with at least 16 GB of free memory ranked by most free memory, prefer under 40% GPU load',devices,office,[activity])
assert.equal(custom.rank, 'bytes')
assert.deepEqual(custom.filter,{op:'And',items:[{field:'cpu',limit:600},{field:'bytes',limit:16e9}]})
assert.deepEqual(custom.prefer,{field:'gpu',limit:400})
console.log('Conditional video binding checks passed')
