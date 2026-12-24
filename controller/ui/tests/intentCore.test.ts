import test from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import {
  INTENT_OP,
  INTENT_OUTCOME,
  INTENT_STATE,
  PlaybackIntentBridge,
  loadMediaIntentCore,
  mediaIntentWasmUrl,
  type MediaIntentCore,
} from '../src/media/intentCore'

import { createMockMediaIntentCore } from './helpers/mockIntentCore'

test('mediaIntentWasmUrl follows Vite BASE_URL under /ui/', () => {
  assert.equal(mediaIntentWasmUrl('/ui/'), '/ui/media-intent.wasm')
  assert.equal(mediaIntentWasmUrl('/'), '/media-intent.wasm')
  assert.equal(mediaIntentWasmUrl('/ui'), '/ui/media-intent.wasm')
})

test('mock core enforces bindings, sequences, pending requests and observations', () => {
  const core = createMockMediaIntentCore()
  assert.equal(core.state(), INTENT_STATE.UNKNOWN)
  assert.equal(core.dispatch(INTENT_OP.BIND, 0, 0), INTENT_OUTCOME.REFUSED)
  assert.equal(core.dispatch(INTENT_OP.BIND, 1, 7), INTENT_OUTCOME.BINDING_CHANGE)
  assert.equal(core.state(), INTENT_STATE.READY)
  // Bind ignores sequence and resets the accepted sequence to 0.
  assert.equal(core.dispatch(INTENT_OP.REQUEST_PLAY, 1, 1), INTENT_OUTCOME.PENDING_ACTION)
  assert.equal(core.state(), INTENT_STATE.READY)
  assert.equal(core.dispatch(INTENT_OP.REQUEST_PLAY, 1, 1), INTENT_OUTCOME.REFUSED)
  assert.equal(core.dispatch(INTENT_OP.REQUEST_PAUSE, 1, 0), INTENT_OUTCOME.REFUSED)
  assert.equal(core.dispatch(INTENT_OP.OBSERVED_PLAYING, 1, 2), INTENT_OUTCOME.OBSERVATION)
  assert.equal(core.state(), INTENT_STATE.PLAYING)
  assert.equal(core.dispatch(INTENT_OP.OBSERVED_PLAYING, 1, 2), INTENT_OUTCOME.REFUSED)
  assert.equal(core.dispatch(INTENT_OP.OBSERVED_PAUSED, 1, 3), INTENT_OUTCOME.OBSERVATION)
  assert.equal(core.state(), INTENT_STATE.PAUSED)
  assert.equal(core.dispatch(INTENT_OP.REQUEST_SEEK, 1, 4), INTENT_OUTCOME.PENDING_ACTION)
  assert.equal(core.state(), INTENT_STATE.PAUSED)
  assert.equal(core.dispatch(INTENT_OP.OBSERVED_SEEKED, 1, 5), INTENT_OUTCOME.OBSERVATION)
  assert.equal(core.state(), INTENT_STATE.PAUSED)
  // A seek before transport confirmation confirms Ready.
  assert.equal(core.dispatch(INTENT_OP.REQUEST_PLAY, 1, 6), INTENT_OUTCOME.PENDING_ACTION)
  assert.equal(core.dispatch(INTENT_OP.OBSERVED_PLAYING, 1, 7), INTENT_OUTCOME.OBSERVATION)
  assert.equal(core.state(), INTENT_STATE.PLAYING)
  assert.equal(core.dispatch(INTENT_OP.OBSERVED_ENDED, 1, 8), INTENT_OUTCOME.OBSERVATION)
  assert.equal(core.state(), INTENT_STATE.ENDED)
  // Ended is terminal for the binding: requests and observations are refused
  // until unbind or a newer bind.
  assert.equal(core.dispatch(INTENT_OP.REQUEST_PLAY, 1, 9), INTENT_OUTCOME.REFUSED)
  assert.equal(core.dispatch(INTENT_OP.OBSERVED_PLAYING, 1, 10), INTENT_OUTCOME.REFUSED)
  assert.equal(core.state(), INTENT_STATE.ENDED)
  // Strictly increasing generation; stale generation commands/events refused.
  assert.equal(core.dispatch(INTENT_OP.BIND, 1, 0), INTENT_OUTCOME.REFUSED)
  assert.equal(core.dispatch(INTENT_OP.BIND, 2, 0), INTENT_OUTCOME.BINDING_CHANGE)
  assert.equal(core.state(), INTENT_STATE.READY)
  assert.equal(core.dispatch(INTENT_OP.OBSERVED_PLAYING, 1, 1), INTENT_OUTCOME.REFUSED)
  assert.equal(core.state(), INTENT_STATE.READY)
  assert.equal(core.dispatch(INTENT_OP.OBSERVED_FAILED, 2, 1), INTENT_OUTCOME.OBSERVATION)
  assert.equal(core.state(), INTENT_STATE.FAILED)
  assert.equal(core.dispatch(INTENT_OP.REQUEST_PAUSE, 2, 2), INTENT_OUTCOME.REFUSED)
  // Unbind remains allowed after a terminal observation and becomes Unknown.
  assert.equal(core.dispatch(INTENT_OP.UNBIND, 1, 99), INTENT_OUTCOME.REFUSED)
  assert.equal(core.dispatch(INTENT_OP.UNBIND, 2, 99), INTENT_OUTCOME.BINDING_CHANGE)
  assert.equal(core.state(), INTENT_STATE.UNKNOWN)
  assert.equal(core.dispatch(INTENT_OP.REQUEST_PLAY, 2, 2), INTENT_OUTCOME.REFUSED)
  assert.equal(core.dispatch(INTENT_OP.BIND, 2, 0), INTENT_OUTCOME.REFUSED)
  assert.equal(core.dispatch(INTENT_OP.BIND, 3, 0), INTENT_OUTCOME.BINDING_CHANGE)
  // A seek while unconfirmed confirms Ready.
  assert.equal(core.dispatch(INTENT_OP.REQUEST_SEEK, 3, 1), INTENT_OUTCOME.PENDING_ACTION)
  assert.equal(core.dispatch(INTENT_OP.OBSERVED_SEEKED, 3, 2), INTENT_OUTCOME.OBSERVATION)
  assert.equal(core.state(), INTENT_STATE.READY)
  core.reset()
  assert.equal(core.state(), INTENT_STATE.UNKNOWN)
  assert.equal(core.dispatch(INTENT_OP.BIND, 1, 0), INTENT_OUTCOME.BINDING_CHANGE)
})

test('bridge binds at sequence 0 and increments sequence for every dispatched call', () => {
  const raw = createMockMediaIntentCore()
  const dispatched: Array<[number, number, number, number]> = []
  const core: MediaIntentCore = {
    reset: () => raw.reset(),
    state: () => raw.state(),
    dispatch: (op, generation, sequence) => {
      const result = raw.dispatch(op, generation, sequence)
      dispatched.push([op, generation, sequence, result])
      return result
    },
    admissionBuffer: () => raw.admissionBuffer!(),
    admitPlaybackJson: length => raw.admitPlaybackJson!(length),
    writeMemory: (offset, bytes) => raw.writeMemory!(offset, bytes),
  }
  const bridge = new PlaybackIntentBridge(core)
  assert.deepEqual(bridge.bind(1), { result: INTENT_OUTCOME.BINDING_CHANGE, sequence: 0 })
  assert.deepEqual(bridge.request(INTENT_OP.REQUEST_PLAY), { result: INTENT_OUTCOME.PENDING_ACTION, sequence: 1 })
  assert.deepEqual(bridge.observe(INTENT_OP.OBSERVED_PLAYING), { result: INTENT_OUTCOME.OBSERVATION, sequence: 2 })
  // A refused bind leaves the current binding intact; every later dispatch
  // still consumes the next sequence number.
  assert.deepEqual(bridge.bind(1), { result: INTENT_OUTCOME.REFUSED, sequence: 0 })
  assert.deepEqual(bridge.observe(INTENT_OP.OBSERVED_PLAYING), { result: INTENT_OUTCOME.OBSERVATION, sequence: 3 })
  assert.deepEqual(bridge.observe(INTENT_OP.OBSERVED_PAUSED), { result: INTENT_OUTCOME.OBSERVATION, sequence: 4 })
  assert.deepEqual(bridge.bind(2), { result: INTENT_OUTCOME.BINDING_CHANGE, sequence: 0 })
  assert.deepEqual(bridge.request(INTENT_OP.REQUEST_SEEK), { result: INTENT_OUTCOME.PENDING_ACTION, sequence: 1 })
  assert.equal(bridge.unbind().result, INTENT_OUTCOME.BINDING_CHANGE)
  assert.equal(bridge.isBound(), false)
  assert.equal(bridge.request(INTENT_OP.REQUEST_PLAY).result, INTENT_OUTCOME.REFUSED)
  assert.deepEqual(dispatched, [
    [INTENT_OP.BIND, 1, 0, INTENT_OUTCOME.BINDING_CHANGE],
    [INTENT_OP.REQUEST_PLAY, 1, 1, INTENT_OUTCOME.PENDING_ACTION],
    [INTENT_OP.OBSERVED_PLAYING, 1, 2, INTENT_OUTCOME.OBSERVATION],
    [INTENT_OP.BIND, 1, 0, INTENT_OUTCOME.REFUSED],
    [INTENT_OP.OBSERVED_PLAYING, 1, 3, INTENT_OUTCOME.OBSERVATION],
    [INTENT_OP.OBSERVED_PAUSED, 1, 4, INTENT_OUTCOME.OBSERVATION],
    [INTENT_OP.BIND, 2, 0, INTENT_OUTCOME.BINDING_CHANGE],
    [INTENT_OP.REQUEST_SEEK, 2, 1, INTENT_OUTCOME.PENDING_ACTION],
    [INTENT_OP.UNBIND, 2, 2, INTENT_OUTCOME.BINDING_CHANGE],
  ])
})

test('real media-intent WASM matches the TypeScript reference reducer', async (t) => {
  const wasmPath = resolve(process.cwd(), 'public/media-intent.wasm')
  if (!existsSync(wasmPath)) {
    t.skip('public/media-intent.wasm has not been built yet')
    return
  }
  const bytes = readFileSync(wasmPath)
  let core: MediaIntentCore
  try {
    core = await loadMediaIntentCore({
      url: '/ui/media-intent.wasm',
      fetchImpl: async () => new Response(bytes, { status: 200 }),
    })
  } catch (error) {
    if (
      error instanceof Error
      && error.message.includes('admission_buffer')
      && error.message.includes('admit_playback_json')
    ) {
      t.skip('public/media-intent.wasm lacks admission_buffer/admit_playback_json; rebuild after core update')
      return
    }
    throw error
  }
  const mock = createMockMediaIntentCore()
  const trace: Array<[number, number, number]> = [
    [INTENT_OP.BIND, 1, 0],
    [INTENT_OP.REQUEST_PLAY, 1, 1],
    [INTENT_OP.OBSERVED_PLAYING, 1, 2],
    [INTENT_OP.REQUEST_PAUSE, 1, 3],
    [INTENT_OP.OBSERVED_PAUSED, 1, 4],
    [INTENT_OP.REQUEST_SEEK, 1, 5],
    [INTENT_OP.OBSERVED_SEEKED, 1, 6],
    [INTENT_OP.REQUEST_PLAY, 1, 7],
    [INTENT_OP.OBSERVED_PLAYING, 1, 8],
    [INTENT_OP.OBSERVED_ENDED, 1, 9],
    [INTENT_OP.REQUEST_PLAY, 1, 10],
    [INTENT_OP.OBSERVED_PLAYING, 1, 11],
    [INTENT_OP.BIND, 1, 0],
    [INTENT_OP.BIND, 2, 0],
    [INTENT_OP.OBSERVED_FAILED, 2, 1],
    [INTENT_OP.REQUEST_PLAY, 2, 2],
    [INTENT_OP.UNBIND, 2, 3],
    [INTENT_OP.REQUEST_PLAY, 2, 4],
    [INTENT_OP.BIND, 2, 0],
    [INTENT_OP.BIND, 3, 0],
  ]
  for (const [op, generation, sequence] of trace) {
    const expected = mock.dispatch(op, generation, sequence)
    const actual = core.dispatch(op, generation, sequence)
    assert.equal(actual, expected, `dispatch(${op}, ${generation}, ${sequence})`)
    assert.equal(core.state(), mock.state(), `state after (${op}, ${generation}, ${sequence})`)
  }
  core.reset()
  assert.equal(core.state(), INTENT_STATE.UNKNOWN)
})

test('loader rejects non-ok responses and modules missing required exports', async () => {
  await assert.rejects(
    () => loadMediaIntentCore({
      url: '/ui/media-intent.wasm',
      fetchImpl: async () => new Response('missing', { status: 404, statusText: 'Not Found' }),
    }),
    /404/,
  )
  const emptyModule = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00])
  await assert.rejects(
    () => loadMediaIntentCore({
      url: '/ui/media-intent.wasm',
      fetchImpl: async () => new Response(emptyModule, { status: 200 }),
    }),
    /does not export/,
  )
})

function leb(value: number): number[] {
  const bytes: number[] = []
  let remaining = value >>> 0
  do {
    let byte = remaining & 0x7f
    remaining >>>= 7
    if (remaining !== 0) byte |= 0x80
    bytes.push(byte)
  } while (remaining !== 0)
  return bytes
}

function wasmSection(id: number, payload: number[]): number[] {
  return [id, ...leb(payload.length), ...payload]
}

function exportEntry(name: string, kind: number, index: number): number[] {
  const utf8 = [...new TextEncoder().encode(name)]
  return [...leb(utf8.length), ...utf8, kind, ...leb(index)]
}

function legacyIntentWasm(): Uint8Array {
  const types = [
    ...leb(3),
    0x60, 0x03, 0x7f, 0x7f, 0x7f, 0x01, 0x7f,
    0x60, 0x00, 0x01, 0x7f,
    0x60, 0x00, 0x00,
  ]
  const funcs = [...leb(3), 0, 1, 2]
  const memories = [...leb(1), 0x00, ...leb(1)]
  const exports = [
    ...leb(4),
    ...exportEntry('memory', 0x02, 0),
    ...exportEntry('dispatch', 0x00, 0),
    ...exportEntry('state', 0x00, 1),
    ...exportEntry('reset', 0x00, 2),
  ]
  const code = [
    ...leb(3),
    ...leb(4), 0x00, 0x41, 0x00, 0x0b,
    ...leb(4), 0x00, 0x41, 0x00, 0x0b,
    ...leb(2), 0x00, 0x0b,
  ]
  return new Uint8Array([
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    ...wasmSection(1, types),
    ...wasmSection(3, funcs),
    ...wasmSection(5, memories),
    ...wasmSection(7, exports),
    ...wasmSection(10, code),
  ])
}

test('loader fails closed when admission_buffer and admit_playback_json are absent', async () => {
  const legacy = legacyIntentWasm()
  // Confirm the synthetic module is valid WASM exporting the legacy reducer.
  const compiled = await WebAssembly.compile(legacy)
  const names = new Set(WebAssembly.Module.exports(compiled).map(entry => entry.name))
  assert.deepEqual([...names].sort(), ['dispatch', 'memory', 'reset', 'state'])
  await assert.rejects(
    () => loadMediaIntentCore({
      url: '/ui/media-intent.wasm',
      fetchImpl: async () => new Response(legacy, { status: 200 }),
    }),
    /admission_buffer and admit_playback_json/,
  )
})
