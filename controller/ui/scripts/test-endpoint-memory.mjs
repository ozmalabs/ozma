import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import test from 'node:test'
import ts from 'typescript'

const source = await readFile(new URL('../src/intent/endpointMemory.ts', import.meta.url), 'utf8')
const js = ts.transpile(source, { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 })
const { readMemory, saveMemory, clearMemory, validMemory } = await import(`data:text/javascript,${encodeURIComponent(js)}`)

const empty = { originId: '', hints: [] }
const a = { deviceId: 'a', name: 'Atlas', alias: 'desk', room: 'Study' }
const b = { ...a, deviceId: 'b', name: 'Vega' }
const memory = { originId: 'a', hints: [a, b] }
const devices = memory.hints.map(({ deviceId: id, name }) => ({ id, name }))

test('declared apps and GPU are scoped, normalized and removed on rename', () => {
  const storage = store()
  const capabilities = { apps: [' Blender ', 'blender', 'Krita'], dedicatedGpu: false }
  saveMemory('one', { originId: '', hints: [{ ...a, capabilities }] }, storage)
  const saved = readMemory('one', storage)
  assert.deepEqual(saved.hints[0].capabilities, { apps: ['blender', 'krita'], dedicatedGpu: false })
  assert.deepEqual(readMemory('two', storage), empty)
  assert.deepEqual(validMemory(saved, [{ id: 'a', name: 'New computer' }]), empty)
  const invalid = { ...a, capabilities: { apps: [42], dedicatedGpu: 'true' } }
  assert.equal(validMemory({ originId: '', hints: [invalid] }, devices).hints[0].capabilities, undefined)
})

function store() {
  const data = new Map()
  return { data, getItem: k => data.get(k) ?? null, setItem: (k, v) => data.set(k, v), removeItem: k => data.delete(k) }
}

test('save and clear are scoped to one user and storage instance', () => {
  const storage = store()
  saveMemory('one', memory, storage)
  assert.deepEqual(readMemory('one', store()), empty)
  assert.deepEqual(readMemory('two', storage), empty)
  saveMemory('two', memory, storage)
  clearMemory('one', storage)
  assert.deepEqual(readMemory('one', storage), empty)
  assert.deepEqual(readMemory('two', storage), memory)
})

test('no storage access without a valid user', () => {
  let accesses = 0
  const storage = new Proxy({}, { get() { accesses++ } })
  for (const user of ['', ' ', 'anonymous', undefined, null, 'x'.repeat(257), 'one\n']) {
    saveMemory(user, memory, storage)
    assert.deepEqual(readMemory(user, storage), empty)
    clearMemory(user, storage)
  }
  assert.equal(accesses, 0)
})

test('unavailable storage and corrupt or oversized records fail safely', () => {
  const blocked = new Proxy({}, { get() { throw Error('disabled') } })
  saveMemory('one', memory, blocked)
  assert.deepEqual(readMemory('one', blocked), empty)
  clearMemory('one', blocked)
  for (const raw of ['{', 'null', '{}', '{"hints":42}', ' '.repeat(300000) + JSON.stringify(memory)]) {
    assert.deepEqual(readMemory('one', { getItem: () => raw }), empty)
  }
})

test('only bounded explicit fields survive storage', () => {
  const storage = store()
  const hint = { ...a, room: ' Study ', alias: ' ', extra: true }
  for (const bad of [null, { ...b, alias: 2 }, { ...b, room: 'x'.repeat(81) }, { ...b, name: '\n' }]) {
    saveMemory('one', { originId: 'a', hints: [hint, bad] }, storage)
    assert.deepEqual(readMemory('one', storage), { originId: 'a', hints: [{ ...a, alias: '' }] })
  }
  saveMemory('one', { ...memory, hints: [a, ...Array(256).fill(null)] }, storage)
  assert.deepEqual(readMemory('one', storage), empty)
})

test('missing, renamed, unnamed or duplicate devices lose hints and origin', () => {
  const remaining = { originId: '', hints: [b] }
  for (const rows of [[], [{ id: 'a' }], [{ id: 'a', name: 'atlas' }], [devices[0], devices[0]]]) {
    assert.deepEqual(validMemory(memory, [...rows, devices[1]]), remaining)
  }
  for (const duplicate of [a, { deviceId: 'a' }]) {
    assert.deepEqual(validMemory({ ...memory, hints: [a, b, duplicate] }, devices), remaining)
  }
  assert.deepEqual(validMemory({ originId: 'a', hints: [b] }, devices), remaining)
})

test('shared labels remain ambiguous and never imply an origin or inferred labels', () => {
  const shared = { originId: '', hints: [a, b] }
  assert.deepEqual(validMemory(shared, devices), shared)
  const unlabeled = { originId: 'a', hints: [{ ...a, alias: '', room: '' }] }
  assert.deepEqual(validMemory(unlabeled, devices), unlabeled)
})
