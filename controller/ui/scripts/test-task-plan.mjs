import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import test from 'node:test'
import ts from 'typescript'

async function load(name) {
  const source = await readFile(new URL(`../src/intent/${name}.ts`, import.meta.url), 'utf8')
  const entities = await readFile(new URL('../src/intent/entities.ts', import.meta.url), 'utf8')
  const js = ts.transpile((entities + '\n' + source).replace(/^import .*$/gm, ''), {
    module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022,
  })
  return import(`data:text/javascript,${encodeURIComponent(js)}`)
}
const { classifyTask } = await load('taskClassifier')
const { planTasks } = await load('taskPlan')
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
