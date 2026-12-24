// Active runtime I2 admission gate for browser playback effects.
//
// The Rust WASM core exposes a 4096-byte writable admission buffer and a JSON
// admission entry point.  This module serializes the exact flat UTF-8 payload
// into that buffer and fails closed whenever any export, write or decision is
// unavailable or invalid.

import type { IntentState, MediaIntentCore } from './intentCore'

export const PLAYBACK_ADMISSION_BUFFER_BYTES = 4096

export type PlaybackAdmissionOperation = 'play' | 'pause' | 'seek' | 'resume' | 'stop'
export type PlaybackAdmissionState =
  | 'unknown'
  | 'ready'
  | 'playing'
  | 'paused'
  | 'ended'
  | 'failed'

export interface PlaybackAdmissionPayload {
  owner_id: string
  encoder_id: string
  destination_id: string
  session_id: string
  generation: number
  sequence: number
  feedback: boolean
  writer_count: number
  stop_reachable: boolean
  status_available: boolean
  operation: PlaybackAdmissionOperation
  state: PlaybackAdmissionState
}

export interface PlaybackAdmissionResult {
  admitted: boolean
  reason?: string
  byteLength?: number
}

const ADMISSION_OPERATIONS: ReadonlySet<string> = new Set([
  'play', 'pause', 'seek', 'resume', 'stop',
])

const ADMISSION_STATES: ReadonlySet<string> = new Set([
  'unknown', 'ready', 'playing', 'paused', 'ended', 'failed',
])

const textEncoder = new TextEncoder()

export function playbackAdmissionState(state: IntentState | number): PlaybackAdmissionState {
  switch (state) {
    case 1: return 'ready'
    case 2: return 'playing'
    case 3: return 'paused'
    case 4: return 'ended'
    case 5: return 'failed'
    default: return 'unknown'
  }
}

function isNonEmptyString(value: unknown): value is string {
  return typeof value === 'string'
    && value.length > 0
    && value.length <= 512
    && value.trim() === value
    && !/[\u0000-\u001f\u007f]/.test(value)
}

function isSafeInteger(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value)
}

export function isValidPlaybackAdmissionPayload(value: unknown): value is PlaybackAdmissionPayload {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false
  const payload = value as Partial<PlaybackAdmissionPayload>
  if (
    !isNonEmptyString(payload.owner_id)
    || !isNonEmptyString(payload.encoder_id)
    || !isNonEmptyString(payload.destination_id)
    || !isNonEmptyString(payload.session_id)
    || !isSafeInteger(payload.generation) || payload.generation <= 0
    || !isSafeInteger(payload.sequence) || payload.sequence < 0
    || typeof payload.feedback !== 'boolean'
    || !isSafeInteger(payload.writer_count) || payload.writer_count < 0
    || typeof payload.stop_reachable !== 'boolean'
    || typeof payload.status_available !== 'boolean'
    || typeof payload.operation !== 'string' || !ADMISSION_OPERATIONS.has(payload.operation)
    || typeof payload.state !== 'string' || !ADMISSION_STATES.has(payload.state)
  ) return false
  // A confirmed playing or paused state must carry a positive observation
  // sequence.  Initial Ready from a fresh open has sequence 0 and may play.
  if (
    (payload.state === 'playing' || payload.state === 'paused')
    && payload.sequence <= 0
  ) return false
  return true
}

/** Serialize the exact flat UTF-8 JSON payload with no extra fields. */
export function serializePlaybackAdmission(payload: PlaybackAdmissionPayload): string {
  return JSON.stringify({
    owner_id: payload.owner_id,
    encoder_id: payload.encoder_id,
    destination_id: payload.destination_id,
    session_id: payload.session_id,
    generation: payload.generation,
    sequence: payload.sequence,
    feedback: payload.feedback,
    writer_count: payload.writer_count,
    stop_reachable: payload.stop_reachable,
    status_available: payload.status_available,
    operation: payload.operation,
    state: payload.state,
  })
}

/**
 * Ask the real WASM admission exports whether one playback effect is allowed.
 * Any missing export, exception, invalid buffer offset or non-1 result is a
 * refusal.
 */
export function admitPlaybackEffect(
  core: MediaIntentCore,
  payload: PlaybackAdmissionPayload,
): PlaybackAdmissionResult {
  if (
    typeof core.admissionBuffer !== 'function'
    || typeof core.admitPlaybackJson !== 'function'
    || typeof core.writeMemory !== 'function'
  ) {
    return {
      admitted: false,
      reason: 'Playback admission is unavailable because the WASM admission exports are missing.',
    }
  }
  if (!isValidPlaybackAdmissionPayload(payload)) {
    return {
      admitted: false,
      reason: 'Playback admission evidence is incomplete or invalid.',
    }
  }
  let bytes: Uint8Array
  try {
    bytes = textEncoder.encode(serializePlaybackAdmission(payload))
  } catch {
    return { admitted: false, reason: 'Playback admission JSON could not be encoded.' }
  }
  if (bytes.byteLength === 0 || bytes.byteLength > PLAYBACK_ADMISSION_BUFFER_BYTES) {
    return {
      admitted: false,
      reason: 'Playback admission JSON exceeds the 4096-byte admission buffer.',
    }
  }
  let offset: number
  try {
    offset = Number(core.admissionBuffer())
  } catch {
    return { admitted: false, reason: 'Playback admission buffer could not be located.' }
  }
  if (!Number.isSafeInteger(offset) || offset < 0) {
    return { admitted: false, reason: 'Playback admission buffer offset is invalid.' }
  }
  try {
    if (!core.writeMemory(offset, bytes)) {
      return { admitted: false, reason: 'Playback admission JSON could not be written to WASM memory.' }
    }
  } catch {
    return { admitted: false, reason: 'Playback admission JSON could not be written to WASM memory.' }
  }
  let decision: number
  try {
    decision = Number(core.admitPlaybackJson(bytes.byteLength))
  } catch {
    return { admitted: false, reason: 'Playback admission decision failed.' }
  }
  if (decision !== 1) {
    return {
      admitted: false,
      reason: 'Playback admission was refused by the media-intent core.',
      byteLength: bytes.byteLength,
    }
  }
  return { admitted: true, byteLength: bytes.byteLength }
}
