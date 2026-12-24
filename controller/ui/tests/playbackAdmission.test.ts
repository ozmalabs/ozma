import test from 'node:test'
import assert from 'node:assert/strict'
import {
  admitPlaybackEffect,
  isValidPlaybackAdmissionPayload,
  playbackAdmissionState,
  serializePlaybackAdmission,
  type PlaybackAdmissionPayload,
} from '../src/media/playbackAdmission'
import type { MediaIntentCore } from '../src/media/intentCore'
import { createMockMediaIntentCore } from './helpers/mockIntentCore'

function basePayload(overrides: Partial<PlaybackAdmissionPayload> = {}): PlaybackAdmissionPayload {
  return {
    owner_id: 'owner:one',
    encoder_id: 'direct',
    destination_id: 'sink:one',
    session_id: 'lease:one',
    generation: 1,
    sequence: 0,
    feedback: true,
    writer_count: 1,
    stop_reachable: true,
    status_available: true,
    operation: 'play',
    state: 'ready',
    ...overrides,
  }
}

test('flat admission JSON has the exact schema fields and state rules', () => {
  const payload = basePayload()
  const parsed = JSON.parse(serializePlaybackAdmission(payload)) as Record<string, unknown>
  assert.deepEqual(Object.keys(parsed), [
    'owner_id', 'encoder_id', 'destination_id', 'session_id', 'generation',
    'sequence', 'feedback', 'writer_count', 'stop_reachable', 'status_available',
    'operation', 'state',
  ])
  assert.equal(parsed.status_available, true)
  assert.equal(isValidPlaybackAdmissionPayload(payload), true)
  assert.equal(isValidPlaybackAdmissionPayload({ ...payload, generation: 0 }), false)
  assert.equal(isValidPlaybackAdmissionPayload({ ...payload, sequence: -1 }), false)
  assert.equal(isValidPlaybackAdmissionPayload({ ...payload, owner_id: '' }), false)
  assert.equal(isValidPlaybackAdmissionPayload({ ...payload, operation: 'rewind' }), false)
  assert.equal(isValidPlaybackAdmissionPayload({ ...payload, state: 'playing', sequence: 0 }), false)
  assert.equal(isValidPlaybackAdmissionPayload({ ...payload, state: 'paused', sequence: 0 }), false)
  assert.equal(isValidPlaybackAdmissionPayload({ ...payload, state: 'playing', sequence: 2 }), true)
  assert.equal(isValidPlaybackAdmissionPayload({ ...payload, status_available: undefined }), false)
  assert.equal(playbackAdmissionState(0), 'unknown')
  assert.equal(playbackAdmissionState(1), 'ready')
  assert.equal(playbackAdmissionState(2), 'playing')
  assert.equal(playbackAdmissionState(3), 'paused')
  assert.equal(playbackAdmissionState(4), 'ended')
  assert.equal(playbackAdmissionState(5), 'failed')
})

test('admission writes exact UTF-8 bytes into a valid buffer and reads the real decision', () => {
  const core = createMockMediaIntentCore()
  const payload = basePayload()
  const result = admitPlaybackEffect(core, payload)
  assert.equal(result.admitted, true)
  assert.equal(result.byteLength, new TextEncoder().encode(serializePlaybackAdmission(payload)).byteLength)
  assert.equal(core.admissions.length, 1)
  assert.equal(core.admissions[0].raw, serializePlaybackAdmission(payload))
  assert.deepEqual(core.admissions[0].payload, payload)

  const refusedStatus = admitPlaybackEffect(core, basePayload({ status_available: false }))
  assert.equal(refusedStatus.admitted, false)
  const refusing = createMockMediaIntentCore({ admissionResult: 0 })
  assert.equal(admitPlaybackEffect(refusing, payload).admitted, false)
})

test('missing exports, invalid offsets, exceptions and oversized payloads fail closed', () => {
  const missingCore: MediaIntentCore = {
    reset() {}, state() { return 0 }, dispatch() { return 0 },
  }
  const missing = admitPlaybackEffect(missingCore, basePayload())
  assert.equal(missing.admitted, false)
  assert.match(missing.reason ?? '', /exports are missing/)
  assert.equal(isValidPlaybackAdmissionPayload(basePayload({ status_available: 'yes' as unknown as boolean })), false)

  const badOffset = createMockMediaIntentCore({ admissionOffset: -1 })
  assert.equal(admitPlaybackEffect(badOffset, basePayload()).admitted, false)
  const tooFar = createMockMediaIntentCore({ admissionOffset: 50_000 })
  assert.equal(admitPlaybackEffect(tooFar, basePayload()).admitted, false)

  const throwing = createMockMediaIntentCore()
  throwing.admissionBuffer = () => { throw new Error('boom') }
  assert.equal(admitPlaybackEffect(throwing, basePayload()).admitted, false)
  const throwingAdmit = createMockMediaIntentCore()
  throwingAdmit.admitPlaybackJson = () => { throw new Error('boom') }
  assert.equal(admitPlaybackEffect(throwingAdmit, basePayload()).admitted, false)

  const oversized = admitPlaybackEffect(
    createMockMediaIntentCore(),
    basePayload({ session_id: 'x'.repeat(5000) }),
  )
  assert.equal(oversized.admitted, false)
  assert.match(oversized.reason ?? '', /incomplete or invalid|4096/)
  // Invalid schema evidence is refused before touching the WASM buffer.
  const untouched = createMockMediaIntentCore()
  const invalid = admitPlaybackEffect(untouched, basePayload({ state: 'playing', sequence: 0 }))
  assert.equal(invalid.admitted, false)
  assert.equal(untouched.admissions.length, 0)
})
