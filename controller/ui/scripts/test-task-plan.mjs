import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import test from 'node:test'
import ts from 'typescript'

async function load(name) {
  const source = await readFile(new URL(`../src/intent/${name}.ts`, import.meta.url), 'utf8')
  const entities = await readFile(new URL('../src/intent/entities.ts', import.meta.url), 'utf8')
  const operations = await readFile(new URL('../src/intent/operations.ts', import.meta.url), 'utf8')
  const js = ts.transpile([entities, operations, source].join('\n').replace(/^import .*$/gm, ''), {
    module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022,
  })
  return import(`data:text/javascript,${encodeURIComponent(js)}`)
}
const { classifyTask } = await load('taskClassifier')
const { planTasks, compose, registry, resolvePlan } = await load('taskPlan')
const plan = async text => planTasks(await classifyTask(text, false), [{ id: 'node:a', name: 'Atlas', type: 'node' }])

test('room relationships respect the chosen reference, provenance and port direction', async () => {
  const screen = { direction: 'sink', media_type: 'video' }
  const location = { physical: { space: 'Office', quality: 'user', mobile: false } }
  const devices = [
    { id:'a', name:'Atlas', location, ports:[screen] },
    { id:'b', name:'Vega', location, ports:[screen] },
    { id:'c', name:'Camera', location, ports:[{...screen, direction:'source'}] },
    { id:'d', name:'Tablet', location:{physical:{...location.physical,mobile:true}}, ports:[screen] },
  ]
  const ctx = { originId:'a', pictureId:'b', hints:[{deviceId:'b',name:'Vega',room:'Studio'}] }
  const list = async (where, context = ctx) => planTasks(await classifyTask('List displays in '+where,false),devices,context)[0].result
  assert.match(await list('this room'), /1 display — Atlas/)
  assert.match(await list('the same room as the current picture'), /1 display — Vega/)
  assert.equal(await list('this room',{...ctx,originId:'missing'}),undefined)
  assert.equal(await list('Office currently online'),undefined)
  assert.match(await list('Office',{...ctx,hints:[{deviceId:'b',name:'Old',room:'Studio'}]}), /2 displays/)
})

test('typed results can be reused explicitly or through a requested conversion', async () => {
  const steps = await plan('List computers then count them then multiply the result by 2')
  assert.equal(steps[2].result, '2')
  assert.equal(steps[2].source, 2)
  const implicit = await plan('List computers then multiply the count by 3')
  assert.deepEqual(implicit[1].operations, ['count','calculate'])
  assert.equal(implicit[1].result, '3')
  assert.equal((await plan('List computers and calculate 5 * 5 then multiply the count by 2'))[2].result, '2')
  assert.equal((await plan('Calculate 2 * 2 then multiply the count by 2'))[1].result, undefined)
  assert.equal((await plan('List computers then multiply it by 2'))[1].result, undefined)
  assert.match((await plan('List devices and list computers then count them'))[2].detail, /Which earlier/)
  assert.equal((await plan('Calculate 7 / 0 then multiply it by 2'))[1].result, undefined)
})

test('composition validates the entire path before running adapters', () => {
  const target = {name:'display',inputs:['label'],output:'text',effect:'local',requires:[],run:x=>x}
  const source = [{id:1,type:'code',value:42}]
  const transform = {name:'lookup',inputs:['code'],output:'label',effect:'local',requires:['catalog'],run:()=> 'Office'}
  const grants = new Set(['catalog'])
  assert.equal(compose(target,[transform],source,grants).value,'Office')
  const forbidden = {...transform,run:()=>assert.fail('unapproved adapter ran')}
  assert.equal(compose(target,[forbidden],source,new Set()).value,undefined)
  assert.equal(compose(target,[{...forbidden,effect:'review'}],source,grants).value,undefined)
  assert.equal(compose(target,[forbidden,forbidden],source,grants).value,undefined)
  assert.equal(compose(target,[{...forbidden,inputs:['label']}],source,grants).value,undefined)
})

test('multi-input plans share dependencies and reject incomplete or ambiguous joins before execution', () => {
  const calls = []
  const op = (output, inputs, run) => ({name:output,inputs,output,effect:'local',requires:[],run:(...args)=>{calls.push(output);return run(...args)}})
  const target = op('total',['subtotal','tax'],(a,b)=>a+b)
  const adapters = [op('subtotal',['price','quantity'],(p,q)=>p*q),op('tax',['subtotal','rate'],(s,r)=>s*r)]
  const inputs = ['price','quantity','rate'].map((type,id)=>({type,id,value:[4,5,0.1][id]}))
  const plan = (sources, ops=adapters) => compose(target,ops,sources,new Set())
  const graph = resolvePlan(target,registry(adapters),inputs,new Set())
  assert.equal(graph.root.dependencies[0], graph.root.dependencies[1].dependencies[0])
  assert.deepEqual(calls, [])
  assert.equal(plan(inputs.slice(0,2)).value,undefined)
  assert.equal(plan([...inputs,{id:3,type:'rate',value:0.2}]).value,undefined)
  assert.equal(plan(inputs,[...adapters,adapters[1]]).value,undefined)
  assert.equal(plan(inputs,[adapters[0],{...adapters[1],effect:'review'}]).value,undefined)
  assert.deepEqual(calls,[])
  const result = plan(inputs)
  assert.equal(result.value,22)
  assert.deepEqual(result.sources,[0,1,2])
  assert.deepEqual(calls,['subtotal','tax','total'])
})

test('parallel prerequisites join before the next step', async () => {
  const steps = await plan('List computers and calculate 7 * 3 then calculate 8 + 9')
  assert.deepEqual(steps.map(s => s.dependsOn), [[], [], [1, 2]])
  assert.equal(steps[2].result, '17')
})
test('blocked tasks cannot supply downstream results', async () => {
  const steps = await plan('Restart Atlas then list devices then calculate 9 / 3')
  assert.deepEqual(steps.map(s => s.dependsOn), [[], [1], [2]])
  assert.ok(steps.every(s => !s.result))
})
test('alternatives, conditions and truncated plans do not run', async () => {
  for (const text of ['List devices or calculate 9 / 3', 'If necessary, list devices', Array(9).fill('List devices').join(' and ')]) {
    const steps = await plan(text)
    assert.ok(steps.length && steps.length <= 8 && steps.every(s => !s.result))
  }
})
test('live-state questions never receive a cached inventory as an answer', async () => {
  for (const text of ['Which devices are online?', 'Which computers are connected?', 'Who is using Atlas?']) {
    assert.equal((await plan(text))[0].result, undefined)
  }
})
test('arithmetic accepts only the complete bounded expression', async () => {
  for (const text of ['Calculate 1 + 2 + 3', 'Calculate 1 + 2 kg', 'Calculate 12345678 * 9']) {
    assert.equal((await plan(text))[0].result, undefined)
  }
  assert.equal((await plan('Calculate -7 × 6'))[0].result, '-42')
})
